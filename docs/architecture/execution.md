# Request execution

A request enters through a declared route and keeps its caller identity throughout execution.
The host binds the route to one component operation or to an admitted graph in the supplied release.
A route target calls its operation once, with no graph walk and no retry.
For a graph, the router decides which operation runs next. Native dispatch executes each operation.
A hot HTTP request creates no run or queue row.

## Routing and availability

The HTTP ingress path authenticates the caller before invoking application code.
The host compares the route, operation, permissions, graph, and release facts before dispatch.
The engine owns HTTP authentication and the generated `wamn:operation` binding.
The separate HTTP component looks up one route by method and path through `wamn:ingress/routing`.
It calls typed application exports through `wamn:operation`.
The cloud implements the operation boundary over PostgreSQL. The edge implements it over its own SQLx SQLite store.
`RouteAuthenticator` checks environment admission and reads the credential of a protected route.
The cloud uses [`PlatformRouteAuthenticator`](../../crates/authentication/src/route_authentication.rs). The edge checks the role set on the device for [platform calls](#device-ingress).
Publish decides authorization, and the runtime trusts the loaded release.
An application's components compose at build into one component, so a call inside an application reaches no host.
The host begins a transaction for an operation whose admitted operation declares one, whatever SQL it holds. The required permission is the entry's own operation, and nothing derives into it.
The host makes sure that the original caller holds the entry, once, before the entry runs. A caller holds exactly the permission rows of its roles.
Component membership alone grants no permission to call an operation.

An application host checks admission for each request before it checks the route’s auth policy.
The host reads its admission flag from `platform.env` through the project’s SQL login, which inherits `wamn_app`. No row means active.
The mirror records whether both the project and its env are active.
The host keeps that answer in its [auth memory](#auth-memory).
When the mirror reports inactive, every route answers 503 with the code `env-inactive`. This includes anonymous routes.
A failed read answers 503 `authentication-unavailable`.
The control host checks the org and project flags for its own routes. An edge device reads no status.
The [status routes](#host-run-routes) of the control host write the row.

An attachment with auth policy `none` has no principal, so it cannot write.
[Route deployment](../../crates/release/src/publish_release.rs) treats a `signature` attachment the same way, and refuses an anonymous attachment to a registered operation or an operation that begins a host transaction.

The signature policy is `{"modes":["signature"],"header":"X-Signature","credential":"<handle>"}`.
Package authoring cannot declare it: the package manifest, the build and the CLI have no signature option.
The host resolves the handle through the connection facts reader for its project.
After a valid signature, the runtime returns the connection's active service principal with that principal's grants.
The HTTP connection uses HMAC with SHA-256 and the same header as the route.
The credential is `{"secret":"…"}`.

The ingress authenticates requests before it reads the body except on signature routes.
On signature routes, the ingress first reads the body under the route and adapter limits.
The host computes HMAC-SHA256, a keyed body digest, over these exact bytes.
It compares the digest with the header signature in constant time.
The header value is `sha256=<lowercase hex>`.
A missing, malformed, or incorrect signature or credential returns 401 with an empty body before delivery.
An inactive connection also returns an empty 401.
If a database read or credential decryption fails, the host logs a warning and returns 503.

After verification, delivery follows the same JSON mapping and intent rules as a `none` route with the same body.
Signature authentication adds no timestamp or replay window.

The method of a route follows from the type of its operation, and no author writes it.
Deployment uses GET for a route to a `get`, `query` or `projection` operation. It uses POST for other routes.
A GET carries exactly one request item in its query string.
The router applies the body limit even though it takes the operation input from the query string.
Each top-level member is one parameter, and its value is the compact JSON text of the member.
The client encoder sorts parameter names and uses one escaping format so its requests share cache entries.
The parser accepts any parameter order and valid escaping, and parses each value as JSON.
The router refuses malformed JSON and targets longer than 8 KiB with HTTP 400 and `invalid-target`.
The CLI and HTTP router use the same Rust module to write and read the query. [Read queries](../../crates/routes/src/read_query.rs)

The host derives the default `Cache-Control` value of each read route from its operation type and auth policy.
A `get` sends `no-cache`, and a `query` or `projection` sends `max-age=10, stale-while-revalidate=60`.
`RouteDefinition.supports_changes` records whether the compiled read declares `input.changes`.
Only on such a route does an object in the request field `changes` select a [changes read](#changes).
Ingress sends `no-cache` for that read.
Each is `private`, unless the auth policy of the route is `none`, and then it is `public`.
A successful read also sends `Vary: Authorization, Cookie`.
Writes and failed reads send `Cache-Control: no-store`.
[`read_cache_control`](../../crates/routes/src/http_route_data.rs) owns the values.

## Signed file results

A package marks a custom operation's UUID result field with `result.signed_reads`.
For example, `"signed_reads": {"document": {"lifetime_seconds": 60}}` marks the declared result field `document`.
Omitting `lifetime_seconds` selects 900 seconds. The package condition refuses zero, longer lifetimes, unknown fields, and fields with another type.
Only an operation with a permission can declare a signed read.

Admission carries the marking in the main output schema under `x-wamn-signed-reads`.
The release pins that schema in the component descriptor.
After the operation returns, the host replaces each marked file UUID with a signed URL.
The host signs under the operation's grant and the file's application and connection generation.
A signing failure refuses the whole result.
A direct file GET still refuses private files, including requests from administrators.

The host signs marked application results after commit or replay, using the retained invocation authority.
These responses use `no-store` and no ETag because their URLs expire.
The write log retains UUIDs. Each replay signs fresh URLs after the stored result returns.
Typed native calls use the same signing step before the host returns their result.
The guest interface stays unchanged.

## Host-run routes

A host-run route is a route that the host answers with a fixed handler instead of a component.
It follows the same rules for routing, credentials, browser request checks and operation grants.
The fixed route sets live in [`wamn-routes`](../../crates/routes/src/host_route.rs) and are built with the platform.
An edge serving manifest names the sets it serves in `host-routes` and leaves out the member when the list is empty.
The package crate reserves the `wamn_control` id for native routes and the `wamn_workflow` id for workflow references.
The native route table uses the `wamn_control` id and declares its version and path prefix in [`host_route.rs`](../../crates/routes/src/host_route.rs).
A host route derives its sealed operation ID and attachment ID from those constants.
A JSON host route also derives its path from the route prefix.
For example, `permission.mine` is `wamn-control:permission/mine@0.10.0`, at `/wamn_control/permission/mine`, with the attachment id `wamn-control-permission-mine-http`.

There are two sets.
The application host serves the `app` set.
Its routes admit a PAT or a session and read the project environment database of the release.
Control serves only the `control` set. It accepts a browser or CLI session.
Native ingress serves the control routes directly. Control loads no HTTP guest.
Control roots have no release record.
Deployment refuses an authored attachment under `/wamn_control/`.

[`HostRouteDelivery` in the host](../../services/host/src/host/host_route.rs) serves the application route set of the loaded release.
[`HostRouteDelivery` in control](../../services/control/src/host_route.rs) serves the control route set.
It refuses an attachment outside the native platform endpoints.
The caller must match the attachment, and the route makes sure of its operation grant as any route does.
An application route with `Admin` authority requires the active application role `admin`.
A control route with `ProjectAdmin` authority requires an org admin or a project admin of the target environment.
An application route with `Granted` authority accepts `admin` or an active role with a permission row for that operation.
`permission.grant` writes such a row, and `permission.list` marks the operation `grantable`.
A JSON host route takes one request item and returns one outcome.
A read carries its input as the item, and a write carries `request_id` and its input under `value`.
On success, the host returns HTTP 200 with `[{"request_id", "value"}]`.
A declared refusal also returns HTTP 200 with `[{"request_id", "error": {"code", "detail"}}]`.
A read has no `request_id`.
The host returns HTTP 400 `malformed-json` for malformed JSON.
For a request that fails its schema, the host returns HTTP 400 `schema-invalid` with the JSON pointer in `error.data.pointer`.
The ingress guest and native JSON and file routes reject a header that fails `HeaderValue::to_str`.
They return HTTP 400 `invalid-header` with the header name in `error.data.header`.
The host returns HTTP 403 `permission-denied` for a route grant refusal.

Native file upload uses `POST /api/<app>/files` with a byte stream and requires the `wamn-control:file/put` permission.

| Application route | Answer |
| --- | --- |
| `wamn-control:permission/mine@0.10.0` | `admin`, and the stable references the caller holds. An `admin` holds every operation the release serves. |
| `wamn-control:user/lookup@0.10.0` | Returns all project users and services, including inactive entries. Each entry has `id`, `type`, `email`, `display_name` and `active`. |
| `wamn-control:number-counter/set@0.10.0` | Authority `Granted`. Takes `app`, `sequence`, `counter`, `key` and the `int64` `value`, and sets that counter. Returns `value`. Declared refusals include `invalid_input`, `sequence_not_found`, `counter_not_found`, `counter_assigned_per_key`, `idempotency_conflict`, and `permission_denied`. |
| `wamn-control:number-sequence/set@0.10.0` | Authority `Granted`. Takes `app`, `sequence`, and `pattern`. Returns the stored `pattern`. See [Changing a pattern](data-access.md#changing-a-pattern) for the declared refusals. |
| `workflow.author` | Application admin. Takes a format 0.3 `graph` and optional `execution_role`. Stores a disabled immutable version. |
| `workflow.enable`, `workflow.disable` | Application admin. Take `workflow_id` and `version`. Change which version accepts new runs. |
| `workflow.list` | Application admin. Lists workflow versions for the application. |
| `workflow.run` | Application admin. Takes `workflow_id`, `run_as`, `input_json` and `idempotency_key`. Admits a durable run and returns `run_id`. |

All ten role routes require `ProjectAdmin` authority. Each request includes `project` and `env`.

| Control route | Additional input | Result |
| --- | --- | --- |
| `wamn-control:role/list@0.10.0` | None | `roles` contains every role in name order. Each entry has `name`, `active` and `admin`. |
| `wamn-control:role/create@0.10.0` | `role` | Creates an empty role and returns `created`. |
| `wamn-control:role/deactivate@0.10.0` | `role` | Suspends grants but keeps assignments and permissions. Returns `deactivated`. |
| `wamn-control:role/activate@0.10.0` | `role` | Restores grants and returns `activated`. |
| `wamn-control:permission/list@0.10.0` | `role` | Returns `role`, `admin` and `operations`. |
| `wamn-control:permission/grant@0.10.0` | `role`, `operation` | Stores one permission and returns `rows_added`. |
| `wamn-control:permission/revoke@0.10.0` | `role`, `operation` | Removes one permission and returns an empty object. |
| `wamn-control:user-role/list@0.10.0` | None | `users` contains active users and all service principals in order by email and ID. |
| `wamn-control:user-role/grant@0.10.0` | `user_id`, `role` | Assigns the role to a user or service and returns `granted`. |
| `wamn-control:user-role/revoke@0.10.0` | `user_id`, `role` | Removes the assignment and returns `revoked`. |

| Other control route | Answer |
| --- | --- |
| `wamn-control:connection/authorize@0.10.0` | ProjectAdmin authority. Takes `project`, `env`, and `name`. Returns `authorization_url` for an authorization code connection. |
| `wamn-control:connection/finish-authorization@0.10.0` | ProjectAdmin authority in the environment that `state` names. Takes `state` and either `code` or `error`. Only the user who started the authorization can finish it. Returns `project`, `env` and `name` of the connection. |
| `wamn-control:control/mine@0.10.0` | Takes optional `limit` and `cursor`. Returns `org_admin` and `projects`. Each entry has `project` and `admin_envs`, the active environments that the caller administers. An org admin sees all active environments. Other callers see only projects with at least one such environment. |
| `wamn-control:app/mine@0.10.0` | Lists browser apps the caller can open in every active environment and returns the current eligible default. |
| `wamn-control:app/default@0.10.0` | Sets or clears the caller's default app. The choice must be in the caller's list. [HTTP contract](control.md) |
| `wamn-control:user/list@0.10.0` | Each member has `principal_id`, `email`, `display_name`, the org membership `status`, the global `principal_status` and `org_admin`. Org admins and project admins in the org can read it. |
| `wamn-control:user/access@0.10.0` | Takes `principal_id` and optional `project`. Returns `user`, `projects` and `restarted`. Each project has `project`, `state` and `envs`. Each environment has `name`, `state`, `member` and `admin`. |
| `wamn-control:user/create@0.10.0` | Takes `email` and `display_name`. Creates or reuses a user and activates its org membership without sending mail. Answers `principal_id` and `enrolled`. |
| `wamn-control:user/invite@0.10.0` | Takes `email`, `display_name` and optional `org_admin`, `project_admins` and `memberships`. Both lists contain `{project, env}` entries. Returns `principal_id`, `enrolled` and `invited`. |
| `wamn-control:user/activate@0.10.0` | Takes `principal_id` and reactivates the existing membership and enables sign-in. It restores no grants or revoked logins. |
| `wamn-control:user/deactivate@0.10.0` | Takes `principal_id`, removes the member's environment memberships, project roles and org roles in the org, then makes the membership inactive. Identity turns off the login if no active membership remains. |
| `wamn-control:project/list@0.10.0` | Lists the org's projects as `{name, active}`. `active` is a boolean. |
| `wamn-control:org-admin/grant@0.10.0` | Takes `principal_id` of an active member and writes only the explicit `org-admin` grant. Authorization derives access below it. |
| `wamn-control:org-admin/revoke@0.10.0` | Takes `principal_id` and removes only `org-admin`. Other explicit grants stay. |
| `wamn-control:env/list@0.10.0` | Takes `project`. Returns `envs` with `{name, state}` for each environment that the caller administers. |
| `wamn-control:env/status@0.10.0` | Answers the shared host rollout, workload conditions, package digests, and revisions for one project of an environment. Adds nullable counts `users_with_role`, `roles`, and `memberships`. |
| `wamn-control:log/read@0.10.0` | Granted authority, on the management origin only. Org admins and project admins of the named environment can read logs. Other callers need current access to that project environment and an active role with this permission there. Takes `project`, `env`, `app`, `start`, `end`, `lowest`, optional `connection_id`, `run` and `trace_id`, and `row_limit`. Answers `rows` and an optional `incomplete` reason. [Operations](../operations/deployment.md#read-application-logs) |
| `wamn-control:connection/copy@0.10.0` | Takes `project`, `name`, `source_env` and destination `env`. The caller must administer both environments. Returns the destination connection summary (see below). |
| `wamn-control:connection/test@0.10.0` | The caller must administer the named project environment. Takes `project`, `env`, integration `name`, candidate `parameters`, optional `credential`, and optional `version`. Answers `{ok: true}` or `{ok: false, error}`. Writes nothing and stops after ten seconds. |
| `wamn-control:project/create@0.10.0` | Creates a project with no environment. An invalid project name returns `invalid_input` with `detail.field` set to `project`. |
| `wamn-control:member/list@0.10.0` | Takes `project` and optional `env`. Returns `members`. Each entry has `principal_id`, `email`, `display_name`, `org_admin`, `admin_envs` and `envs`. |
| `wamn-control:member/grant@0.10.0` | Takes `project`, `env` and `principal_id` of an active member, and writes the membership of that environment. |
| `wamn-control:member/revoke@0.10.0` | Takes `project`, `env` and `principal_id`, and removes the membership of that environment. It refuses while org or project administration covers the membership. |
| `wamn-control:project-admin/grant@0.10.0` | Takes `project`, `env` and `principal_id`. Grants `project-admin` to an active member in that environment. Returns `principal_id`, `project`, `env` and `project_admin` (`true`). |
| `wamn-control:project-admin/revoke@0.10.0` | Takes `project`, `env` and `principal_id`. Removes only that grant. Memberships stay. Control refuses the request if the user holds `org-admin`. Returns `principal_id`, `project`, `env` and `project_admin` (`false`). |
| `wamn-control:env/activate@0.10.0` | Takes `project` and `env`, and makes the environment active. Answers `project`, `env`, `status` and `job`. |
| `wamn-control:env/deactivate@0.10.0` | Takes `project` and `env`, and makes the environment inactive. Answers `project`, `env`, `status` and `job`. |
| `wamn-control:project/activate@0.10.0` | Takes `project` and sets its active flag. Answers `project`, `status` and `jobs`. |
| `wamn-control:project/deactivate@0.10.0` | Takes `project` and clears its active flag. Answers `project`, `status` and `jobs`. |

The [connection summary](../../crates/routes/src/host_wire.rs) from `connection.copy` identifies the destination with `id`, `name`, `org`, `project` and `env`.
It includes `integration_type`, `auth_type`, `external_system_id`, `target_id`, `authority`, `active_generation`, `service_principal_id`, `status` and `parameters`.
It also includes `log_level`, `log_payload`, `credential_created_at`, `credential_created_by`, `refresh_status`, `expires_at`, `versions` and `deprecated_fields`.

`env.status` also answers three nullable `int32` members.
`users_with_role` counts each `platform."user"` row of type `user` with at least one active role.
`roles` counts the active roles in the project environment.
`memberships` counts explicit rows in `identity.project_env_membership` for the selected project and environment on the control connection.
Inherited administration adds no membership row.

The first two counts share one query through the existing environment administration login, within a read-only transaction.
Each count read has a two-second timeout, and both reads run concurrently.
A failed or timed-out read logs a warning and returns null for its counts, without failing the runtime status answer.

The control service reads the shared host Deployment and application WorkloadDaemonSets from the recorded environment namespace.
It reads the package digest and content revision from each WorkloadDaemonSet.
The content revision stays the same after a rollback restores that revision's saved manifest.

An application route runs under the administration credential, in a host-owned READ COMMITTED transaction that binds the caller and the sealed operation id.
A host-run write stamps that sealed operation id in its history entries.

The system database decides who can administer roles.
Control checks the caller before each role request and again in the system transaction.
It commits that transaction and releases the writer lock before it calls Kubernetes.
A copy of `admin` in the project database cannot authorize a role change.

Only `permission.list` reads workloads. Control lists WorkloadDaemonSets in the environment namespace.
It selects those whose `wamn.env` annotation matches the host status name for the org, project and environment.
It decodes each component's `localResources.config["wamn.app"]` value as `AppConfig`.
Each matching workload must supply at least one configuration.
If Kubernetes fails to return the workloads, control returns `app_operations_unavailable` before it opens the project transaction.
Control also refuses the list if a workload lacks an app configuration or a configuration is unreadable.
It gives the same refusal if the org, project or environment differs from the target.
The detail names `env` in `field`. The message identifies the failed read or the affected workload.
Control never returns a partial list.

For each role request, control reads the environment's platform login Secret from Kubernetes through `ProjectLogins`.
The seven writes read only this Secret. Control does not cache the login.
If it cannot read the Secret, it returns `app_write_incomplete` without changing the project database.
Control uses the login to open one project transaction and binds the caller and the sealed operation ID.
Only the seven writes take the same operation grant lock as release reconciliation.
The three lists take no grant lock. No role request takes the deployment lock.

`user_role.list` returns `id`, `type` (`user` or `service`), `email`, `display_name`, `roles` and `admin_covered` for each active user and active service principal.
The list includes inactive roles because control can revoke them.
`admin_covered` means that the project database contains the projected `admin` assignment.
Only org and project admin grants determine that assignment. Role commands cannot change `admin` directly.

`permission.list` returns one entry per stable reference in reference order.
It combines public operations from all deployed apps, enabled request workflows in the project database, all application host routes,
control routes with `Granted` authority (`log.read`) and the role's stored permissions.
An unknown role returns `role_not_found`. For `admin`, the `admin` flag is true and no permission rows exist.

| Field | Meaning |
| --- | --- |
| `operation` | The stable reference. |
| `apps` | The names of all deployed apps that serve the operation, in name order. Every deployed app serves each application host route. Only the workflow's own app serves a request workflow. |
| `host_route` | The reference identifies a native route. |
| `served` | At least one app serves the operation or control serves it. |
| `grantable` | An authored role can receive the permission. |
| `admin_only` | The host route requires `Admin` authority. |
| `selected` | The role has a stored permission row for this reference. |

Role routes can also refuse a request with `admin_fixed`, `admin_covered`, `invalid_input`, `operation_not_grantable`, `permission_not_held` or `user_not_found`.
`user_role.grant` and `user_role.revoke` return `user_not_found` with `detail.field` set to `user_id` for unknown principals, inactive users and disabled services.
Control checks the role before the principal, so a refusal of the role comes first.
See the [route contracts](../../crates/routes/src/host_route.rs) for declared refusals and the [role commands](../operations/deployment.md#user-roles) for examples.

The control reads `project.list`, `user.list`, `user.access`, `env.list`, `member.list`, and `control.mine` accept optional `limit` and `cursor` members.
Either member starts paging. `limit` accepts integers from 1 through 100 and defaults to 100 in paging mode.
An explicit null or a wrong JSON type returns HTTP 400 `schema-invalid`. A request with neither member returns every row.
Each answer adds nullable `next_cursor` and `total` members. `control.mine` repeats `org_admin` on every page.
`total` is the full count only when a first page exhausts the set, or a whole-result request reads everything.
Later pages return null totals, even on the last page. No list runs a count query.
`member.list` shows only users with access to at least one environment that the caller administers.
For each user, `envs` lists those environments and `admin_envs` lists the ones that the user administers.
If the caller supplies `env`, control restricts both lists and the users to that environment.
The query applies the filter before the keyset and the limit. An org admin gets an empty list for an unknown environment. An explicit null returns HTTP 400 `schema-invalid` at `/0/env`. A blank name returns `invalid_input` with `detail.field` set to `env`.

`user.access` reads one user and the projects the caller can administer. The optional `project` restricts the result to one project.
Each active project includes only the environments that the caller administers.
For the selected user, `member` indicates effective access and `admin` includes administration through `org-admin`.
An org admin can see inactive projects with empty environment lists.
If the user does not belong to the org, the result contains a null user and an empty project list.

A cursor is an opaque token for the next page. Each query resumes after its last key and reads at most `limit + 1` rows.
Projects sort by project identifier. Environments sort by environment name within the project.
Users and members sort by email, then principal UUID. SQL comparisons use the same database collation as the order.
Cursors encode canonical compact JSON as unpadded base64url and bind the operation, authenticated principal, org, applicable project, the `member.list` environment or its absence, and order.
The `user.access` cursor also binds the addressed user and the caller's org admin status.
If a valid cursor carries the caller's previous org admin status, `user.access` returns the first page and sets `restarted`.
Malformed or mismatched cursors return `invalid_input` with `detail.field` set to `cursor`. An integer within the `i32` range but outside 1 through 100 names `limit` in that field.
Every page repeats authorization. Pages reflect current data, so an email change can move a user between pages.
The native HTTP contract is version 0.10.0. `env.status` returns the whole result.

`control.mine` reads `wamn_system` through the `control` login of the org.
An org member can read this summary. The console shows administrative pages only to org admins and project admins.

Application hostnames serve control routes with `Member` authority for the landing page. App discovery uses current project access in each environment.
Org administration routes need a current `org-admin` row of the caller in the token's org. They answer 403 `permission-denied` without it.
An org admin can administer every project environment in the org.
Other callers need a current `project-admin` grant for the named project and environment on each `ProjectAdmin` route.
Control rejects a missing or invalid `env`. For `connection.copy`, control checks both `source_env` and `env`.
Membership and project admin changes require administration in the environment of the grant.

For `env.list`, `integration_type.list` and `member.list` without `env`, a project admin must administer at least one environment of the named project.
For an inactive project, `env.list` returns 200 to an org admin.
The list includes each environment name and its active or inactive state.
For the same project, `env.list` returns 403 with `permission-denied` to a project admin.
With `env`, `member.list` requires administration in that environment.
For `user.list` and `user.access`, one environment of any project in the org suffices.

Control checks the caller's authority before the command.
Control opens a system transaction on a second `control` login, which holds one write at a time.
The transaction sets the caller and sealed operation id in its [caller settings](data-access.md#actors), then checks the same authority for the same targets again.
For role, connection, service, token and device writes, control commits this second check before opening the project database transaction.
Changes to membership, org admins and project admins use [`wamn_identity::identity::org`](../../crates/identity/src/identity/org.rs).
[`wamn_env::env_org`](../../crates/env/src/env_org.rs) owns project creation, environment enumeration, and environment status writes.
A refusal is a declared error of its route, with the input member it names in `field`: `invalid_input`, `project_not_found`, `env_not_found`, `user_not_active`, `user_not_found`, `admin_covered` or `user_refused`.
A write that changes administrative authority or membership also changes the application rows of each environment it covers, one transaction per environment, with the project's administration login.
Control reads the project login Secret from the environment namespace.
Every authority mutation commits its system rows before application projection.
Route projection locks `identity.org_membership` for the principal and org, then reads current authority and its version.
It commits the system read before opening the project database.
If an environment fails, the route answers `app_write_incomplete` with that environment and the environments that completed.
The system mutation remains committed.
Control's maintenance loop also reconciles each recorded project environment from current system authority.
It reads versioned authority under the org membership locks and commits before it starts the project transaction.
The project transaction skips an older version, so a stale read cannot undo a revoke that the project database already applied.
The provisional period is 60 seconds. An unavailable database does not stop the other copies.
The four status routes need `org-admin`. A route updates the flag on its target in `registry.env` or `registry.project`.
The same transaction advances `registry.org.status_version` and records any NATS revocations for identity to publish.
Control commits and releases its writer before it contacts identity or a project database.
One query reads both flags and the org version together. A project environment is active only if both flags are true.
Control writes the result to `platform.env` only if the row is absent or the version is newer.
If a copy fails, the route returns `app_write_incomplete`. The system change stays committed.
Each entry in `jobs` names the environment in `env` and its compute Job in `job`. The list can be empty.
If a project status route returns `job_not_started`, `detail.env` lists the environments where submission failed.
`detail.completed` lists the Jobs that started. They can still be running.
`env.operation_status` takes `project`, `env` and `job`.
An org admin can use `env.operation_status` and `project_env.deactivate` even when the project is inactive.
A project admin can use both routes only for an active project in an environment they administer.
The maintenance pass repairs missing or stale copies one database at a time. Identity retries unpublished revocations.
There is no fixed delay for status changes. The host caches an active answer for `revocation_seconds`.
A read that started before the write can cache the old answer after the write.
If control admits a connection administration request before a grant revoke or project deactivation commits, the request can finish.
Status changes preserve data, memberships and roles. Deactivation pauses the CDC reader.
Control calls identity over HTTPS with a projected service account token for the `wamn-identity` audience.
`user.create` and `user.invite` call `POST /users` before writing the membership.
`user.invite` also writes the requested grants. Control calls `POST /invitations` only when the user has no password.
Control checks contact details before it calls identity. It answers `user_refused` when identity refuses the user.
After the membership commits, `user.activate` and `user.deactivate` call `POST /users/disable` before they update project copies.
Control attempts the project writes even if identity fails. An environment failure takes precedence and returns `app_write_incomplete`.
Otherwise, a failure in identity or project preparation returns `user_write_incomplete`.
Retry the same request to repeat both steps even when the membership already has the requested state.
The control set also serves `app.deploy`, `app.rollback`, `app.stop`, `schema.diff`, `schema.apply`, `schema.reset`, and `operation.status`.
Each route requires `ProjectAdmin` authority for `project` in the host's organization.
The request names `project` and `env`.
The server builds the command and credential references after it repeats authorization and resolves the target.
Each start route returns a Kubernetes Job name.
`operation.status` compares that Job's target and reads its state and bounded log tail.
The service submits Jobs through the shared runner. Control and its workers append lifecycle events to the system database under the same command ID and caller.
[Deployment routes](../operations/deployment.md#application-and-schema-operations) defines inputs, credential target, deadlines, and result bounds.

The [native route types](../../crates/routes/src/host_wire.rs) define the request and result schemas. The platform UI generates its request and result types from the control OpenAPI document.
Only control serves `user.list`. It lists org members. Use `user_role.list` for role assignments in one project environment.

The native control service has no application release or guest connection.
`wamn-control` serves it for one org.
It reads owning role credentials for authenticated administration. An application host never holds the control login.
See [Native control](control.md) for the installer configuration and worker interface.

A read also carries an ETag, which the host derives and compares.
A `get` has a strong ETag from the manifest digest of the release and the revision field of the record that it returns.
The generator writes the revision column of the model into each `get` contract. The model's operations name that one column as `revision_field`.
A `get` of a model with no revision column has no strong ETag, and the generated client index names that model.
A `query` or `projection` has a weak ETag from the manifest digest, declared relation names, and the WAL position captured at read setup.
A changes read has a weak ETag from the manifest digest and the `next_cursor` it returns.
The route uses the cursor in place of the saved WAL position.
The [model version source](data-access.md#model-versions) covers commits from every host and can also change after unrelated writes.
Deployment reads the relations and revision field from the compiled operation contract. A history table stands for its model relation.
The router forwards `If-None-Match` on a GET, and the host compares it with the weak comparison.
For a list, the host applies the operation grant and captures the WAL position before the read snapshot.
The route component runs the list or `get` and then compares the tag.
On not-modified, the router answers 304 with the ETag, the `Cache-Control` and `Vary` of the route, and no body.
A `get` without a revision field or a list without declared relations has no ETag.
A `get` tag follows `row_version`, so a row that is deleted and created again under the same natural key can match an old tag.
The separate HTTP component owns the tags.

The entry-only `wamn:operation/operation@0.1.0` interface also provides `wal-position()`.
For a read, it returns the saved WAL position without a database call. Outside an open operation, it returns `not-begun`.
The [operation boundary](data-access.md#the-write-log) owns its transaction lifetime.
The separate route component computes ETags and handles conditional reads for base routes.
The routing provider also projects the ETag inputs from the loaded release.
Those inputs declare the release digest and either the result's revision field or the sorted relations for a list.
A get without a revision field and a list without relations carry no ETag inputs.
The guest receives the type and fields as data, without application-specific names in the route code.

The route projection caps the declared page maximum of a base read at the platform ceiling of 50,000 rows.
The entry refuses a read whose limit is above that maximum before it authorizes the operation.
Host routes and graph attachments carry no entry ceiling.
`RouteDefinition.read_limits` carries page bounds, their JSON type, and whether the limit accepts `null`.
It also carries required band starts from the released input schema.
The entry enforces those bounds and keeps the existing HTTP 400 pointer response.

`RouteDefinition.operation_deadline_ms` carries the host operation limit.
The entry measures one shared budget with its monotonic clock.
An unreached item receives `timeout` with the message `not reached before deadline` and claims no key.
The host epoch deadline remains the hard execution bound.

Authentication retains incoming trace context in the HTTP Store, including anonymous requests.
PostgreSQL callbacks restore that context when they create spans.
The host records operation delivery counters at begin, commit, and rollback.
A dropped open operation records an execution failure and releases its authority.

A `query` replies with one page: the outcome list of one item, with the rows under `item` and the cursor under `next_cursor`.
The entry writes the page as one JSON body.
The entry bounds a page by the declared contract maximum, usually 100, and by the platform ceiling.
The generated typed export validates the remaining input.
The memory of a read is bounded by the statement's declared limit and the platform ceiling.
The test `a_read_page_maximum_stops_at_the_platform_ceiling` in [`http_route_data`](../../crates/routes/src/http_route_data.rs) shows the ceiling.
The test `a_read_above_its_declared_maximum_is_refused` in [`app_routes_kind`](../../tests/journey-tests/tests/app_routes_kind.rs) shows the refusal.
The route component invokes the application through the host converter.
The typed query returns its page. The host retains the read's WAL position for a list ETag.
Platform endpoints use native handlers. Workflows and edge calls use the shared operation entry.

The shared entry calls one typed export under one invocation authority.
The host refuses an empty command list before it claims a request or calls the guest.
It sends each command element to the guest in a separate call.
The operation owner claims each write request before execution and returns stored outcomes on replay.
SQL claims share the transaction of their work. Operations without a host transaction commit their claims before external effects.
In the cloud the store is the [write log](data-access.md#the-write-log).
The edge owns one SQLx SQLite file with one writer.
Its claims are unique by partition, stable operation reference and caller key. The partition holds the edge organization ID.
The device loop and platform calls share admission and dispatch. Only platform commands use claims.
The device loop checks the result of each frame without storing it.
A connection with store and forward saves outgoing writes independently. The sender deletes each request after the platform accepts it.
A changed request under the same key is a conflict. A finished key returns its stored outcome.

<a id="unknown-outcome"></a>

A POST or PATCH has an unknown outcome if the host sends it without an idempotency key and loses the answer.
Dispatch starts when the connection is ready to send the request, after any TLS handshake.
A timeout, transport failure, lost response or guest cancellation after dispatch can leave the outcome unknown.
The same rule applies to a second attempt after HTTP 401 or 403, even if the guest receives the first response.
A [topic message](platform-services.md#when-the-host-sends) that is sent without a transaction has an unknown outcome if the host gave it to the connected NATS client and got no answer from JetStream.
The attempt limit, the operation deadline or a guest cancellation can end the wait for that answer.
A failure before the send or a refusal from JetStream is a known outcome.
If the operation returns an error without a host transaction, the host keeps the unfinished claim and answers `outcome-unknown`.
If the component fails the whole request instead, the HTTP caller gets 503 `execution-failed`, and the host still keeps the claim.
If the operation returns a value, the host commits as usual.
With a host transaction, an error rolls back the claim with the work. A repeat can send the call again.

An unfinished cloud write-log claim answers `in-progress` for 35 seconds, then `outcome-unknown`.
This includes the 30-second maximum call duration and five seconds for clock skew.
The edge uses a 30-second bound on its own clock.
Outbound HTTP calls end at least one second before the invocation deadline.
A late completion records its result, and the next retry returns it.
Unfinished claims expire after 30 days, far above the maximum call duration.
The client checks the external system before sending a new key.
A retry that the write log answers commits nothing, so change capture publishes no event for it and no post-commit work runs a second time.
Deployment reads `idempotency_path` from the compiled operation contract and writes it to the route as `idempotency`.
The server hashes parsed JSON with sorted object keys. It leaves out `request_id` and the key field.
It preserves scalar spelling and array order. A retry with changed input is an idempotency conflict.

A host or graph route input that fails its schema returns HTTP 400 with the code `schema-invalid`.
Base routes keep this response for declared page and band limits.
Their generated typed exports refuse other invalid input through the operation contract.
The body carries the RFC 6901 pointer of the offending value in `data.pointer`:

```json
{"error":{"code":"schema-invalid","data":{"pointer":"/0/change/created_by"}}}
```

For an unexpected property, the pointer names that property.
An unparseable payload carries the root pointer `""`.
The [route validator](../../crates/engine/src/ingress.rs) and the [HTTP route adapter](../../packages/guests/ingress/src/lib.rs) own this response.

An unknown hostname returns the native 404 response.
An explicit hostname in the release returns 503 while its route binding is absent.
The adapter adds no `Retry-After` header and leaves application responses unchanged.
A selected route whose native dispatch handle disappears still returns 404.
Wildcard expansion, operator aliases, and readiness based on route bindings remain absent.

The [expected-host adapter](../../crates/engine/src/expected_router.rs) owns this narrow response distinction.
Service readiness does not establish route-aware traffic removal.
The native route controller can reach Pods directly, so a readiness change alone does not remove every rebind outage.

## Native dispatch

One native application owns a loaded release or frozen candidate.
One host serves current selections and releases pinned by unfinished runs together.
The host reads current selections from the Helm release projections.
After restart, it also reads unfinished runs and loads their original catalog manifest bytes.
It verifies each digest before preparing that release.
A failed preparation refuses that release and reports its pinned runs. Other release queues continue.
Release preparation does not control process readiness.
Each project deployment, application, and digest has one execution owner.
Applications can select identical release bytes. They share verified bytes and compiled code, while each keeps its own execution authority.
The host prepares releases independently and starts each ready queue immediately.
A release stays resident while selected, while an unfinished run pins it, or while a workload or invocation retains it.
Native dispatch reuses compiled component bytes. Each call gets a fresh store for guest memory and resources.
The [application chart](../../deploy/charts/app/templates/workloads.yaml) sets `poolSize: 0` for `ingress` and omits `poolSize` for application components. Both settings use fresh stores.

An application is one composed component, and it loads as its own native workload.
Publication records the separate route component in the release's entry record.
The host starts that pinned component and loads application components separately.
The host reads the route table at bind.
The route component requests the definition for each method and path.
Each request calls the host's operation interface, which invokes typed `run` in the application's store.
The release chart uses a fresh store for each route request.
The host serves platform endpoints natively under the same ingress host.
Local publication records an absolute `file:` reference to a digest-named artifact. The existing local file loader makes sure of its bytes before binding.

No two applications share a store, and wash-runtime links no application to another.
A call across applications is a workflow call through the host.

Each call receives a new host-owned invocation scope.
Host service calls use that scope, and cancellation revokes it independently of native store teardown.
A retained guest context cannot select the next call's permissions.
One absolute deadline covers initialization and execution.
A guest cannot extend that deadline.

Connection activation changes the generation selected for new work.
Admitted runs never substitute a newer connection generation for their pin.
Connection effects refuse a changed generation, an inactive connection, or an unavailable pinned credential.
Superseded generation records remain immutable. Retaining a record does not extend the lifetime of its credential.


The host bounds each requested node deadline to 1–30,000 milliseconds and continues execution.
Nested calls inherit the enclosing deadline.

Caller authority ends immediately. Physical teardown follows native cancellation rules. The engine sets wash-runtime's abandoned-call grace to zero, so a cancelled call's store traps at its next epoch yield and returns its memory.
Credential tests retain the exact pinned generation rules above.

A chart host derives its guest memory budget from its cgroup: three quarters of the 768Mi limit, which is 576 MiB.
A process memory guard at 90 percent of the limit refuses guest growth and new workloads in every mode.
The guard samples resident memory once per second, so it is not a hard allocation cap.
The host enforces the guest memory budget and raw-socket egress policy ([native alignment](native-alignment.md#retained-wamn-implementations)).
The pinned wash runtime refuses growth beyond the shared guest budget.
The host flags `--guest-memory-mode` and `--socket-egress` each accept count or enforce.
Both default to enforce. Each linear memory has a 256 MiB ceiling.
The shared guest memory budget remains derived from the container limit.
Existing route and queue admission limits and deployment memory limits remain independent.
Wasmtime's [pooling allocator](../../crates/engine/src/engine.rs) reserves capacity for core instances. Guest state stays in each call's store.
The host defaults to 64 KiB of resident linear memory, 4 KiB of resident table memory, and 8 KiB of resident async stack memory per allocator slot.
These values change residency only. They do not increase slot counts or memory ceilings.
Wasmtime leaves async stack zeroing disabled, so its async stack residency value has no effect under this configuration.
Native epochs bound guest execution. Duration metering does not grant instruction fuel.
All cleanup paths retain their resource bounds and return failures to their owner.

The [engine operation module](../../crates/engine/src/operation.rs) dispatches exports through resolved wasmCloud targets.
The workflow host plugin selects the exact sibling and export using the application configuration on `ingress`.
It installs the run's SQL and connection authority before each invocation.
A route reports a retryable or rate-limited error as the failure that a graph reports after its last attempt.
The caller decides whether to send a new request.

Typed operation inputs and successful results contain owned lists or records.
Admission tests the context, node errors, and every nested value.
It refuses store-owned resources at these boundaries.
A composed call inside an application uses the typed entrypoint.
The host converts HTTP and dynamic JSON using the called export's WIT type.
A JSON column or field uses `wamn:node/types.json-value`, a record with one `encoded-json` string.
The converter recognizes this record shape and carries any JSON value through it.
Text fields keep the WIT `string` type.
The converter derives deletion markers from absent change data. It omits that data from a deleted row.
A refusal without details returns an empty object. Absent optional refusal details stay omitted.
Before execution, the host binds each invocation in one registry with a shared lifetime and trace context.
`wamn-plugin` owns identity, event depth, the transaction with its unsent [topic messages](platform-services.md#when-the-host-sends), and the WAL position.
`wamn-connection` owns the release context and the attested connection invocation.
SQL binding makes sure that the release and identity match before execution.
HTTP, storage and integration dispatch read the connections record from the same registry.
The [guest logger](#diagnostic-logging) reads identity from the workload binding or the active invocation.
The scope retains signing authority through commit and replay.
Cancellation or shutdown revokes both records. Normal completion releases them after result signing.
The release chart starts the workflow component as the `service` of every application WorkloadDaemonSet.
Every host pod runs one instance of each application, so each workflow service runs once on each host pod.
Admission keys a schedule tick by its due minute and a data change by its source event id. The run's unique idempotency key makes the second admission return the existing run.
The instances pull data changes from one durable consumer, so each message goes to one instance at a time.
A lease of an expired run locks the run with `SKIP LOCKED` and advances the lease generation. Renewal, checkpoint and completion require the lease owner and generation.
It uses the pinned `platform.workflow.image` and imports `wamn:workflow`, `wasi:clocks`, and `wasmcloud:nats/jetstream@0.1.3`.
The [workflow plugin](../../services/host/src/host/workflow.rs) serves the `wamn:workflow` interfaces.
`wamn-plugin` implements run admission, leases, checkpoints, and settlement on the caller’s authorized connection.
The host uses the project platform login and binds `wamn_run` as the transaction's search path.
Admission gives the first lease to the winning insert.
A recovery call takes an expired lease and preserves the Response checkpoint.
Workflow runs have no event ordering guarantee.

The host opens a write transaction with `BEGIN ISOLATION LEVEL READ COMMITTED`.
The [write log](data-access.md#the-write-log) retry depends on that isolation level.
For a guest read, the host captures the WAL position in a short read-only transaction and commits it.
In the same PostgreSQL message, it starts the operation with `BEGIN ISOLATION LEVEL REPEATABLE READ`, runs `SET TRANSACTION READ ONLY`, and sets its caller.
The statement that sets the caller takes the snapshot that the operation uses.
A read takes no transaction id and writes no row.

The [trust rulings](data-access.md#application-sql-trust) govern application SQL.
A guest that sends `COMMIT` can commit part of an operation and set another caller for its own later statements.

The commit or rollback batch ends the transaction and resets the session in one round trip.
It does not test which transaction it ends.
The host returns the connection to the pool if the reset succeeds.

For a logged update, the host opens the transaction, sets the identity, emits `wamn.transaction`, and claims the key in one batch.
The begin batch carries the key and request hash as escaped literals, just as the commit batch carries the result.
If the insert finds an existing key, a separate read gets the stored claim from a fresh snapshot.
The guest runs only for a new claim.
The guest waits for its SQL result before it returns the value that the write log stores.
The host finishes the write-log claim through `platform.finish_write_log` and commits.
A missing finish row causes a SQL error, and the host rolls back.
If application SQL ended the host transaction, no caller remains, so the finish refuses with SQLSTATE `WAMN3` through `platform.require_caller`.
The host then reports `outcome-unknown` and leaves the claim open.
A write with no claim calls `platform.require_caller` in its commit batch, and it gets the same result.
A two-step claim stores its result through `platform.complete_write_log`.
A cold connection also prepares its statements.
No counter trigger, changed-relation read, or counter reset runs on the write path.

The host sets the executing principal in the `wamn.principal_id` setting of each transaction.
[Record history](data-access.md#record-history) stamps that principal on every write.

- An authenticated caller of a route binds its principal id.
- Native event admission, [Data change handlers](platform-services.md#data-change-handlers) and [topic handlers](platform-services.md#topic-handlers) run as the workflow user.
- A schedule delivery binds the environment's `workflow` user.
- A workflow run binds its execution principal.
- A legacy queue delivery or management candidate case binds `wamn:executor`.

The `wamn.operation` setting holds the executing operation.
A node binds the operation token of the entry that it runs. A composed callee runs under that token.
An event workflow binds the token of its operation.
A host queue lease, reap, renew, or complete transaction binds the `wamn:executor` credential-class identity.
An absent operation sets an empty value, which reads as NULL. Each transaction sets its own caller.
The [record history log](data-access.md#history-tables-and-the-log-trigger) records the operation in each entry.

The `wamn.app` setting holds the operation's application name from `env.yaml`.
A base operation uses the map application that holds its declaring package.
A component outside the composed entry uses the same map.
The `number_counter.set` and `number_sequence.set` routes bind the requested application after they make sure that the release serves it.
Other host routes, host queue transactions, and platform reads bind no application.

An absent application binds an empty value, so a pooled connection keeps no earlier application.
PostgreSQL renders [document numbers](data-access.md#numbering) for the application that `wamn_authority.current_app()` returns.
An insert can take the number in its own statement.
The guest accessors for taking or reading a number each use one statement in the operation transaction.

A platform transaction that only reads binds no principal and no operation.
Every host read still sets its own caller. There is no autocommit read path.
The host keeps `search_path` and `statement_timeout` local to the transaction.
The accessors in `wamn_authority` read the caller settings of the current transaction. Application SQL can change them, which the [trust rulings](data-access.md#application-sql-trust) accept.


## Diagnostic logging

Native services and the cluster and edge hosts write one JSON line per event to stderr through the shared encoder crate `wamn-log-event`.
`wamn-observability` uses it. The CDC reader and the edge use it directly.
Native Rust code uses `tracing`. Trace sampling does not suppress logs.

The calling thread encodes each event as JSON.
It then gives the finished line to one writer thread for each process, which writes it to stderr.
The caller never waits for stderr or for queue space.
The queue holds at most 64 MiB in `wamn-host` and 8 MiB in every other service.
Each line counts with its allocated size until its write ends.
If a line does not fit, the logger drops it and counts it.
After the next successful event write, the writer thread reports the drop count.
The report is a `warn` event with the message `log events dropped` and `fields_json` `{"dropped": N}`.
The writer keeps the count until it writes the full report.
If the report write fails, the writer adds any new drops and tries again after the next successful event write.
The writer thread retries an interrupted write.
On any other write error, the writer thread loses only that line and continues with the next line. The lost line does not count as dropped.
A failed write can leave part of the line on stderr, so the next line can be unreadable too.
If the writer thread cannot start or stops, the logger drops later lines, and the call continues.
At exit each service waits at most 1 second for the queue to empty.
If a shutdown takes longer, the process can lose events that are still in the queue.

Each event carries `schema_version` (1), `event_id` (UUIDv7), `time` (UTC), `service`, `severity`, `message`, `origin` and `audience`.
Severity ranges from `trace` through `debug`, `info`, `warn` and `error` to `critical`.

- `origin` identifies the source. Native code uses `native`. The [WAMN log function](../operations/building.md#logging-from-a-component) uses `guest`. Stock `wasi:logging/logging@0.1.0-draft` uses `wasi-logging`.
- `audience` identifies who can read the event. Native events default to `platform`. The host selects `application` for guest logs only when it knows all four values of `org`, `env`, `project` and `app`. Incomplete identity always gives `platform`.
- The host takes identity from the workload binding or invocation. The envelope can also carry `component`, `workload`, `package`, `digest`, `operation` and `run` when known. A valid trace context adds `trace_id` and `span_id` even for unsampled traces.

Generated application worlds do not import `wamn:log/logging@0.1.0`.
The guest helper in `packages/crates/guest` carries the import, so only a guest that calls the log function has it.
The host binds the logger for every workload. The application chart binds logging imports without a connection.
The host treats guest messages and WASI context as text. It never parses them for structure.
It stores developer fields or WASI context in `fields_json`, a string containing a JSON object.
Guest data cannot set envelope fields, even when the names match.
The host logs each line of guest stdout at `info` and stderr at `error` with only the workload identity.
The app chart gives every application workload the `wamn:log` host interface, so the host wraps printed output for every component of the workload.
A line longer than 16 KiB becomes several events, and each event lists `message` in `truncated`.

The encoder limits `message` to 16 KiB of UTF-8 and `fields_json` to 1 MiB including JSON escapes and punctuation.
It skips keys that do not fit. It shortens oversized values as text, including non-string values.
It cuts text at UTF-8 character boundaries before it serializes the envelope.
The encoder lists `message`, `fields_json` or both in `truncated` when it shortens or omits data.
The encoder drops a line if it reaches 16 MiB including the newline.

### Outbound HTTP diagnostics

When a [bound HTTP call](platform-services.md#outbound-http) ends, the host compares the result's severity with the connection's threshold.
If the severity meets or exceeds the threshold, the host writes one `connection call` event to stderr.
This also applies when the caller cancels the call.
The OTLP log export never receives this event or its bodies.
A logging failure never changes the result or retries the call.

[Set the connection options](../operations/deployment.md#project-integrations-and-environment-connections) with `connection.write` and read them with `connection.get`.

| Setting | Default on creation | Effect |
| --- | --- | --- |
| `log_level` | `warn` | Minimum severity to log. Accepts all six levels above. |
| `log_payload` | `true` | Allows request and response body text in the event. Set to `false` to omit both. |

Later writes and credential changes keep each setting they omit.
The host reads both settings from `platform.connection` with the [live connection fact](#connection-memory).
Changes apply on the next call even when the host reuses cached data.

**Confidential data.** WAMN removes its own credentials from the diagnostic.
A caller's body or a provider's response can still contain confidential data or an echoed secret.
Anyone who can read the logs can read that data.
Set `log_payload` to `false` where this is unacceptable.

| Severity | Call result |
| --- | --- |
| `critical` | Unbound or incompatible connection, denied authority, invalid attestation, unavailable credentials or unauthorized connection |
| `error` | Timeout, transport failure, unavailable client, lost response, uncertain effect or HTTP status of 500 or above |
| `warn` | HTTP 400 to 499, or cancellation without a known failure or uncertain effect |
| `info` | HTTP status below 400 |

`debug` and `trace` only lower the threshold.
If a call has more than one fact in this table, the event uses the highest severity before the threshold check.
A credential or OAuth retry belongs to the same call.
If the retry fails and the caller gets the first response, the event describes that response and records the retry outcome and any known status in `failed_attempt`.
The severity is the higher of the severity of the returned response and the severity of the retry outcome.
A transport failure on either attempt marks the effect as `uncertain` and sets the severity to `error`.

If the caller drops the call, or the invocation signal fires during DNS, OAuth or the destination request, the event sets `cancelled` to `true`.
The invocation signal fires on explicit cancellation and on deadline expiry.
A dropped call has the outcome `cancelled`.
The outbound HTTP deadline falls at least one second before the invocation deadline.
A normal timeout before the response head gives the outcome `timeout`.
The invocation signal does not fire, so `cancelled` stays false and the event omits it.
A deadline or an explicit cancellation while the host reads the response body gives the outcome `response_lost`.
The event keeps any known outcome, returned response, failed attempt and uncertain effect beside `cancelled`.
A timeout or cancellation after dispatch marks the effect as `uncertain`, as does any transport failure.
See [how an unknown outcome affects the claim](#unknown-outcome).

With a trusted application identity, the host sets `audience` to `application` and records the requested requirement even if no connection is bound.
Otherwise it sets `audience` to `platform`.
The envelope includes `connection_id` when known and the available run and trace identifiers.
`fields_json` records the requirement, direction, method, target, duration, outcome, headers and body details.
It includes the integration type, principal and HTTP status when known.

The host captures the guest request before it adds credentials or changes the query.
The target keeps the base URL when known, the path and the query names. Every query value becomes `redacted`.
In both directions the host masks credential and session header values, including `Authorization`, `Cookie`, `Set-Cookie` and configured API key and HMAC headers.
In both directions the host masks the whole value of `Location`, `Content-Location`, `Referer` and `Link`.
The host does not parse URLs or `Link` values in headers.
It masks the whole value of any other header that contains `?` or `//`, because the value can hold a URL.
These header rules do not depend on `log_payload`.
It keeps repeated safe header values within the header limits.
The host does not remove a credential that is in the URL path or inside a request or response body.
If a provider puts a credential there, the event contains it.
If the host cannot identify the authentication settings, it masks all header values.
If the connection settings are unavailable, the host marks `policy` as `unresolved`.
It keeps the result's severity, uses the `warn` threshold, masks all header values and omits body content.
It never fetches settings or reads extra bytes just for logging.
Platform credential exchanges, including OAuth token requests and responses, never contribute bodies.

The envelope holds `request_body` and `response_body` separately.
Read `request_body_disposition` and `response_body_disposition` in `fields_json` to distinguish omitted content from literal text.

| Disposition | Body field |
| --- | --- |
| `present` | All observed UTF-8 text, up to 1 MiB per body |
| `cut` | Longest complete UTF-8 prefix that fits in 1 MiB |
| `disabled` | `__wamn_nope` because capture is off |
| `binary` | `__wamn_nope` because the bytes are invalid UTF-8 |
| `none` | No body field |

The host records each known body size in bytes.
If a response body read fails after the headers arrive, the event keeps the status and redacted headers.
It records `response_body_observed` in bytes and sets `response_body_size_complete` to `false`.

### Guest blobstore diagnostics

The host applies the [outbound connection settings](#outbound-http-diagnostics) to each guest call of `wasmcloud:blobstore`.
The local name lookup and resource drop produce no event.
The host uses the live connection check, including checks on an open handle.
Without a live fact, the host uses the `warn` threshold and sets `policy` to `unresolved`.
It keeps the connection ID when known.

Each qualifying call produces one outbound event, including a call cancelled while the host reads a guest stream.
The event uses the same trusted identity and trace as outbound HTTP.
The declared alias is the `requirement`, and the operation is the `method`.
The `target` is the guest key, limited to 1024 bytes, or the alias for container operations, lists and batches.
The event includes the integration type when known and omits HTTP status.
The `failure` field identifies the cause without backend error text.

| Severity | Result |
| --- | --- |
| `critical` | Missing or invalid authority, incompatible binding, disabled or unusable connection, changed generation or denied backend access |
| `error` | Deadline, backend timeout, transport failure, lost response, uncertain effect or cancellation after dispatch |
| `warn` | Invalid key, read-only binding, unsupported operation, intake failure, oversized listing, existing object or cancellation before dispatch |
| `info` | Success or missing object |

For a valid caller and an undeclared alias, `container-exists` returns `false` with outcome `responded` and failure `unbound`.
The default `warn` threshold hides this `info` event.
The same lookup with `get-container` is `critical`.
A malformed alias is `warn` for both calls.
Both calls report authority and connection failures at `critical`.
On failure, the guest receives `false` from `container-exists` or `no-such-container` from `get-container`.

A refusal before the first backend request reports `refused_before_dispatch`.
After a request, a refusal reports `refused_after_dispatch` unless a batch delete has succeeded.
A completed metadata read alone does not make the effect uncertain.
For `delete-objects` and `clear`, `requested` counts keys when known and `completed` counts successful deletes.
A refusal after one or more successful deletes reports `partial`.
Cancellation keeps both available counts and marks the effect as uncertain after dispatch.

The host never reads object content for logging.
For either `log_payload` setting, the `write-data` request and `get-data` response use `__wamn_nope` with disposition `object-content`.
The event includes the byte count when known, including zero for an empty read.
A missing object has no response body and uses disposition `none`.

### Signed inbound route diagnostics

The host writes one `connection call` event for each request to a route with the `signature` policy.
Requests to routes with other policies produce no such event.
The event has the same envelope, trace and redaction rules as [outbound HTTP](#outbound-http-diagnostics), with `direction` set to `inbound`.
The host owns the event. The ingress guest supplies only the HTTP status that it selected, through `finish` in `wamn:ingress/routing`.

| Outcome | When the host writes the event |
| --- | --- |
| `unauthenticated` | At once, when authentication refuses the request. `status` is the status of the refusal. |
| `responded` | When `finish` arrives for an authenticated request. `status` is the selected status. |
| `unfinished` | When the host cleans up a request that has no refusal and no `finish`. There is no `status`. |

The guest calls `finish` once, after it selects the response.
That includes an answer of 400 for malformed JSON or for input that the route schema refuses.
`status` does not prove that the client received the response.
The connection can still fail while the host sends it.
A request that the guest refuses before authentication produces no event, for example a body over the route limit.

The `failure` field names the cause when the host knows it.
For an authenticated request, it is the first refusal or error of the operation.
The public response does not change, and it never shows this cause.

| Severity | Result |
| --- | --- |
| `critical` | Refused: `inactive_connection`, `unreadable_secret`, `unbound_connection`, `connection_unavailable`, `caller_refused` or `admission_unavailable` |
| `error` | HTTP status of 500 or above, or an unfinished request with a known operation failure |
| `warn` | Refused: `missing_signature`, `invalid_signature` or `environment_inactive`. HTTP 400 to 499. An unfinished request without a known failure. |
| `info` | HTTP status below 400 |

The threshold is the `log_level` of the connection that the route names.
If authentication did not read a connection, the threshold is `warn` and `policy` is `unresolved`.
The host uses the connection settings that authentication reads. It makes no extra read for the event.
`connection_id` is absent when authentication fails before it finds the connection, for example without a signature.

`method` and `route` come from the trusted route definition, never from the request.
`fields_json` also records the integration type, the principal, the duration and the request headers when known.
The host always masks the signature header of the route and the API key or HMAC header that the connection configures.
If the connection is unresolved or its HTTP authentication settings cannot be read, the host masks all header values.

| Body | Content |
| --- | --- |
| Request body of a refused or unfinished authentication | `__wamn_nope` with disposition `unauthenticated`. The event has no size, because the host does not read the body for it. |
| Request body of an authenticated request | The same as outbound HTTP, under `log_payload` and the same limits |
| Response body | No body field, and disposition `unobserved`. The host does not see this body. |

The edge device service writes the same events, with `audience` set to `platform`.
It has no connections, so it refuses each signed request with `unbound_connection`.

## Workflows

A workflow is an authored graph that belongs to one application.
Its entry is Request, Schedule or Data change.
The workflow service reads format 0.3 graphs and calls each sibling and export named in the graph through `wamn:workflow/node.call`.
Its labeled JetStream import selects the `workflow` NATS binding.
The host checks that pair against `wamn.app` on the `ingress` sibling and dispatches to that component.
The same lookup applies to palette nodes.
Each entry passes the stored input unchanged, including when an admin runs the workflow.
Retryable and rate-limited node errors get three attempts by default.
The host creates an authority handle for each Request or run.
The handle specifies who executes, their role, and the lease for a durable run.

A public Request path is relative to `/<project>/<app>/api/flow`.
Web forwards it under `/api/<app>/flow` on the app Service.
The host accepts POST with JSON and authenticates the bearer token.
It checks `wamn-workflow:<app>/<workflow_id>`, also listed by `permission.list` and `permission.mine`.
Each path that ends reaches a Response node.
If a reachable call can write, the host admits a leased run before dispatch. Other Request calls run inline.

The first Response supplies the HTTP status and JSON body.
For a durable Request with pending nodes, the service saves their state in a checkpoint before returning the Response.
The service continues the walk after returning the Response.
If the Request reaches 30 seconds without a Response, the call returns a timeout.
The result of a durable Request run records the Response status and body.

Schedule admission evaluates the five-field cron in UTC for the supplied minute.
The input is `{"due":"<due RFC 3339>"}`, with UTC spelled as `Z`.
The workflow version and UTC minute identify a schedule run.
The host admits only one run across replicas.

The service admits schedules each UTC minute and takes expired leases every 30 seconds.
It starts each leased run immediately and renews the lease while the run is active.

At enable, the host creates one durable consumer in the environment account with one exact subject filter per declared operation.
The host reads the current stream sequence before the enable LSN. The consumer starts at the next sequence.
The service pulls from each enabled Data change workflow's consumer through the stock JetStream interface.
It acknowledges each admitted message and then runs any workflow for which it received a lease.
A permanent refusal ends delivery. The host logs one error with the subject and message ID, without row values.
Storage faults follow the [Data change delivery policy](platform-services.md#data-change-delivery). The service sends progress acknowledgements during long deliveries.
The host verifies the subject and `Nats-Msg-Id` against the event and checks the source package, model and operation.
The workflow receives the whole [CDC event](platform-services.md#events) as input. Read the operation from `op`.
Data change has no built-in condition. Test any condition in the first node after entry.
Delivery is at least once. Events can arrive out of commit order.
Make each handler safe to run again, even long after the first delivery.
A change qualifies when its commit log sequence number is at least the workflow's enable LSN.
The workflow version and source event identity identify a data-change run.
Admission copies `actor` to `invoked_by_user_id` when present.
For the event chain, the run stores only `event_depth`, the incoming depth plus one. Other runs store NULL.
Writes from the run carry its depth. An event at depth 15 starts a run at 16, which stays at 16 after lease recovery.
The host refuses events at depth 16 or higher.

The queue lease stores the owner, generation and expiry.
Only the current owner and generation can renew, record the Response checkpoint or finish the run.
A recovered run loads its original workflow version and calls components from the live workload.
It can resume from the checkpoint in `wamn_run.run.state_json`.

The environment chart deploys one PostgreSQL change data capture (CDC) reader for each project.
The reader loads the publication and slot names from `reader.json` and the replication connection from `connection.json`.
It uses the project's capture login and its own NATS Certificate.
Reset stops the reader before discarding its backlog and broker events.

The executor's database role reads only `id`, `type`, `active`, and `email` from `platform."user"`.
It can insert a principal into a run but cannot change that identity afterward.

The [JSONata node](../../packages/guests/jsonata-expression/src/lib.rs) is a palette node compiled to wasm.
Its parameter `expression` is JSONata text, and the node evaluates it on its input inside the guest.
The result leaves on port `main`, or on the selected port `items`.
The graph can include `input-schema` and `output-schema` in the node's parameters.
The node imports the `wasi:random` version that Rust std links, and the build preserves that import.

### Environment workflows

Each authored workflow version is one row in `catalog.workflow`.
The graph, graph hash, execution policy and trigger columns are immutable.
One version can be enabled for each workflow.
Enabled Request paths are unique per environment and application.
For Data change, disable another enabled Data change version of the workflow first.
The host creates a durable pull consumer for new messages with exact package, model and operation filters.
It then records the PostgreSQL log position in `enable_lsn` and enables the version in one transaction.
The workflow service lists only enabled workflows. Admission skips changes before the recorded position.
If enable fails, the host removes the consumer it created.
After an uncertain commit, it removes the consumer only if it can confirm the version is disabled.
A retry keeps an enabled version with its consumer and replaces a leftover consumer for a disabled version.
If the enabled version lacks a consumer, enable creates one and records a new log position.
Disable opens any required NATS connection before the write transaction and removes the consumer after commit.
The host retains the environment advisory lock through the broker calls.
Author, enable and disable take the environment advisory lock in the project database. Apply and project deactivation take this lock after the system database lock.

An invoker Request runs as its caller with their active role.
An administrator has the `admin` role active. Other callers must hold exactly one role to invoke as themselves.
A Request that uses an execution role runs as the `workflow` user with that role.
Schedule and Data change also run as the `workflow` user with their execution role.
The host reads that role's grants directly. Enable grants no role to the `workflow` user.
An administrator can run an enabled workflow as themselves or as the `workflow` user if the workflow declares a role.

The run stores its workflow version, graph hash, execution principal and role.
The execution and invoker IDs reference `platform."user"(id)`.
The host caches the caller's grants for `revocation_seconds` when it authenticates a workflow request.
Grant changes take effect for new requests within that time, or on the next request when the value is zero.
Before each node call, the host reads the selected role's current grants from the database.

A package ships no workflows or triggers. The environment owns their declarations.

Packages ship only their own components. The platform build owns palette guests. Test workflow examples live under the application test directories; environment authorship owns the running workflows.

## Results and effects

A graph edge carries the declared route envelope.
Items contain either `value` or `error`.
A write item retains its `request_id`. A read item carries none, and its outcomes match its items by position.
Each node consumes that envelope and emits its declared output port.
Edges can name a source output port and a destination input port. The default source port is `main`.
A hop limit bounds graph traversal.
The router does not invent item fan-out or split one emission into independent branches.

A completed database mutation and a later failed effect remain distinct outcomes.
A transport failure or an unknown response does not establish that nothing ran.
Automatic whole-command replay cannot follow from an inner operation's idempotency.

The blob writer stores each successful item and preserves existing error items.
It enriches the value with storage information instead of replacing the original result.
A write failure fails the emission as a whole.

Commands use the [transaction rules](data-access.md#inputs-queries-and-transactions).
Effects use the [host service contracts](platform-services.md), including their exact refusal and outcome types.
No second error vocabulary replaces a public WIT or serialized application contract.

## Caller authentication

The route declares PAT authentication, session authentication, or both.
Both modes use the same operation permissions. Private event handlers remain private.
A personal access token, or PAT, is an opaque bearer credential.
The host uses its project platform login to check the token and the active service row.
A connection PAT also needs an active connection whose service principal matches the token.
The host reads the principal's active roles and operation permissions from the target project database.
The host caches PAT identity and those grants in its [auth memory](#auth-memory) for `revocation_seconds`.
When the value is zero, the host reads both on every call.
Service credentials use their authored application grants and cannot create a user session.
The route authenticator requires neither the platform operator subject nor a system `admin` role.

The host verifies every org access token and resolves its exact `(iss, sub)` to an active user in the project database.
It caches successful resolutions under the project cache lifetime and reads permissions with the local UUID.
The same project grant reader supplies roles for a session and a PAT.
A caller that holds `admin` holds every operation of the serving release. Any other role holds its stored stable references `<package>:<interface>/<operation>`, and the host matches each sealed operation of the release by its reference.
Missing, revoked, expired, or mismatched authority returns 401.
An unavailable project identity or grant read refuses admission with 503.
Logout, reset, account disablement, and membership removal prevent further renewal. Issued access tokens expire within 900 seconds.
A revoked PAT stops authenticating when its cached PAT identity expires.
The host refuses new calls from a disabled service within `revocation_seconds`, or on the next call when the value is zero.
Already admitted work retains its caller. Revocation does not cancel that work or undo its effects.

Create an API identity with `wamn create-api-service`.
Supply the project, environment file, name, display name, one or more `--role` values, and `--lifetime-seconds`.
[Sign in with the CLI](../operations/deployment.md#sign-in-with-the-cli) before you run the command.
The session must belong to the org in the environment file.
Control builds the project login from `registry.project_env` when it connects.
`--emit-secret` names a private JSON output file. The verb prints only the principal id.
Control creates or reuses the service, grants its roles, and issues its PAT in one project transaction. An API service cannot receive the reserved `admin` role through this verb.

### Auth memory

Host authentication keeps positive project facts in its local Moka cache.
A key includes its project environment, so one project's results cannot authorize another.
Deploy reads the applied `revocation_seconds` from the registry and writes it into the workload's `wamn.app` configuration.
The value sets the cache lifetime for environment status, subjects, PATs, and principal grants.
It ranges from 0 to 60 seconds. Zero disables caching for these facts.

The host verifies every session token. A positive subject lookup maps the issuer and subject to the active user UUID.
A PAT cache key also includes the hash of the whole token. The host checks token expiry on every admission.
One read of `platform."user"`, `platform.user_role`, `platform.role`, and `platform.permission` supplies the UUID's current permissions.
The host caches grants for each active principal in each project environment.
Removed grants and deactivated roles take effect within `revocation_seconds`, or on the next call when the value is zero.
Invocation binds and workflow callers use the guest login. Route authentication uses the host's platform login.
Connection answers expire after 60 seconds. Token validity remains bounded by the issuer's expiry and signing keys.

The org audience is `urn:wamn:org:{org}`.
One password login gives one access token for the org, shared by its environments and control routes.
Any active user with an active org membership can log in. Application roles do not decide login eligibility.

Identity signs RFC 9068 access tokens with Ed25519 keys.
The header contains `alg=EdDSA`, `typ=at+jwt`, and `kid`.
The claims are `iss`, `sub` (the principal UUID), `aud`, `exp`, `iat`, `jti`, and `client_id=wamn-web`.
Tokens contain no `roles`, `org`, `authority`, or `csrf` claim.
The `kid` selects a key within the configured issuer.

The token lifetime stays at most 900 seconds.
The signer sets expiry from the start of credential validation and records the signing time in `iat`.
A delay in signing cannot restart the lifetime.
Renewal requires an active principal, an active org membership, and a live password login.
Logout, disable, reset, expiry, or reuse after the 30-second window prevents further renewal.
Authentication deadlines govern new admission and do not cancel accepted work.

The [signer](../../crates/identity/src/session_token.rs) applies the time limits to access-token claims.
The [verifier](../../crates/authentication/src/access_token.rs) requires `at+jwt`, EdDSA, and the configured issuer and audience.
It allows 30 seconds of clock tolerance for expiry and future issuance.
PAT and signature policies on the application host retain their existing behavior.

Identity returns tokens as JSON to `wamn-web`, which sets the browser cookies and returns only the principal ID and expiry times.
The web proxy checks the source of unsafe cookie-authenticated requests before forwarding the session as a bearer token.
Host and control admit sessions only through `Authorization: Bearer`.
The browser stores access and renewal tokens in host-only HttpOnly cookies.
Applications on one hostname share one browser session. A script in one application can call another with the current user’s permissions.
An administrator signs in separately at `https://mgmt.<org>.<domain>`.
The shared browser runtime signs in to the deployment's org and renews on load.
If it can extend the token, it aims to renew a minute before token expiry.
At the login limit, it waits until login expiry.

### Connection memory

The host reads the connection fact from the project database on each call.
The connection ID and project coordinate identify the fact, which includes status, generation, credential UUID, service principal and [diagnostic settings](#outbound-http-diagnostics).
The host caches connection answers for 60 seconds, even when `revocation_seconds` is zero.
It reuses cached generation data while the answer matches the live fact.
Inactive connections refuse new calls.

One credential reader serves the whole host process.
The reader keeps a bounded cache of decrypted values by project coordinate and credential UUID.
If the cache misses or an integration rejects the value, the reader loads the encrypted row through the project platform login.
Calls through the project pool share one read and decryption for concurrent misses on the same credential.
These calls return the connection to the pool before they decrypt the value with the OAuth envelope provider.
On a cache miss, file delete and expose read the encrypted row on the connection that holds their file lock.
These calls decrypt the value after the query ends, without waiting for a read from the pool.
Credential rotation writes a new UUID, which the host sees when it reloads the current connection fact.
An HTTP API response of 401 or 403 tells the host to reload that fact and refresh the credential before one retry.

Inbound signature authentication resolves the credential name through the environment map.
The active connection fact supplies the credential UUID and service principal.
The signature check uses the same credential reader.

The app chart loads each Wasm integration as a sibling component.
The bound integration plugin reads the active connection when the sibling begins a call. [Integration binding](../../crates/plugin/src/integrations.rs)
Typed integration imports use labels, the connection names that code declares.
The host resolves each label by its component digest, package, and name.
HTTP and blobstore share one authority resolver.
Their immutable component declarations, including connection modes, come from the loaded release.
The admitted invocation supplies the workflow position and node configuration.
Connection memory supplies current binding and credential state.
The host does not rebuild release or workflow authority from SQL on an effect call.

Deactivation refuses new calls. It lets calls already admitted finish.
During shutdown, the host stops the queue before native cleanup.

Published versions record which exported interfaces permit writes in `write_interfaces`.
Environment apply refuses a read declaration that imports one of those interfaces.
Host types retain their method and storage enforcement at run time.

`connection.test` and the connection writer apply the same rules to parameters and credentials supplied in the request.
If `connection.test` uses a saved credential, it also applies the credential rules to that value.
The HTTP runtime owns HTTP credential validation.
The route first refuses an inactive connection. It uses the live release's bound version, or the newest published version when no live binding exists.
An explicit version overrides that default.
The host resolves metadata without creating a connection and rolls back its read transactions before network I/O.

An HTTP probe opens TLS and sends one authenticated HEAD on the base path.
GCS and S3 list at most one object under the base prefix.
An S3 probe uses HTTPS and applies the same address and redirect rules as the runtime client.
The probe resolves the host once. It uses those addresses for any retries.
Wasm and native health use the digest cache and a fresh store with candidate values.
The route returns no credential and writes no generation or credential row.

A connection write or a credential change links again, but it never compiles again.
The dispatch keeps at most 1024 links, and it drops a link that no current fact names on the next fact change of that connection.

`connection.authorize` takes `project`, `env`, and `name` under ProjectAdmin authority and returns `authorization_url`.
The `oauth2_authorization_code` connection stores `client_id`, `authorize_url`, `token_url`, and `scopes` in `parameters.auth`.
Its credential contains `client_secret`.
`connection.get` returns `redirect_uri` for registration with the provider.
Calls return `unauthorized` until a finished authorization stores the first token.
Candidate `connection.test` returns `needs an authorized token` for this authentication type.

The provider returns the browser to `/oauth/callback` on the management host, where web serves the console.
Control appends this path to the management origin from `public_origin`.
Register `https://mgmt.<org>.<domain>/oauth/callback` with each provider.
`connection.authorize` builds `state` from the project, environment, and 32 random bytes in base64url.
It stores `state`, the user who started, and an encrypted PKCE verifier for ten minutes.
The console keeps the returned values in memory and removes them from the address bar.
After sign-in, the console calls `connection.finish_authorization` with the code when the user clicks.
After sign-in, the console sends a provider error once. It needs no click because the error finishes nothing.
Control reads the project and environment from `state` and applies the normal admission for that environment.
A malformed `state` gets its refusal before any database, Kubernetes, or network work.
Control finds the pending row by `state` and by the caller. Another caller gets the same answer as for an unknown `state`.
This binds the authorization to its user. No cookie and no signature is necessary.
PKCE binds the authorization code to the verifier through a SHA-256 challenge.
The authorization URL preserves existing query parameters and adds the state, callback address, scopes, and S256 challenge.

The finish request and token refresh share a lease in the project's OAuth token row.
The request uses the project environment's platform login.
A short transaction locks the connection before the pending state and claims the lease.
Control reads the encrypted credential after it commits the lease. It then closes the database connection.
It decrypts the verifier and credential before it exchanges the code and encrypts the token.
Control opens a new project connection and checks the admin right again just before the publish transaction.
The check holds no project transaction. Control releases the system connection after it.
The publish transaction checks the generation and lease and commits the token, state deletion, and success event together.
Loss of admin rights returns `permission_denied` and records a refused event.
A system database error or timeout fails the request. Control records a failed event if the project database accepts it.
Both outcomes release any claimed lease and leave the token and pending state unchanged.
The route returns `authorization_unknown` for an unknown, used or expired state.
Control can also return `connection_changed`, `provider_refused` or `exchange_failed`.
The route also declares `permission_denied`, `invalid_input`, `credential_key_unavailable` and `app_write_incomplete`.
`provider_refused` names a known OAuth error code or `other`. No other provider text reaches the user or the log.
`exchange_failed` includes a `reason`.
The token endpoint can return `invalid_client`, `invalid_grant`, `invalid_request` or `invalid_scope`.
It can also return `unauthorized_client` or `unsupported_grant_type`.
An unknown code or unreadable refusal gives `other`.
An unreadable or unusable success response gives `invalid_response`.
Control returns `endpoint_refused` if the endpoint fails the authority check.
A network failure gives `transport`. A provider or work deadline gives `timeout`.
Control returns `busy` if the wait for the token lease expires or control loses the lease before saving.
A refusal leaves the pending state in place.
Expired or stale states remain until a generation write or deactivation removes them.
A generation write deletes pending states, so a later finish request is refused.

One OAuth module uses `oauth2` with its default HTTP client disabled.
It builds all grants and PKCE requests and validates bearer token characters.
The pinned transport sends each request once and follows no redirect.

Every OAuth type accepts an optional `parameters.auth.token_authority` as an exact `host:port` for HTTPS token requests.
Without it, token requests use the connection authority and its base path.
An explicit token authority permits a separate HTTPS origin with the same address tests and pinned transport.
The host refuses any other token origin before sending a request.
This applies to token fetches, refreshes, candidate health, and authorization code exchanges.
The browser's `authorize_url` stays outside this token boundary.

OAuth storage uses `platform.oauth_token` and `platform.oauth_authorization` in the project database.
The event and the token write name the user who started and finished the authorization.
Only the host connection role and the control role receive table grants.
Each row uses a fresh AES-256 data key and AES-256-GCM encryption.
The encryption authenticates a JSON array as its context. Decryption requires the same context.
The token uses `["oauth-token", connection id]`. The verifier uses `["oauth-verifier", state]`.
An envelope key protects that data key.
`wamn-key` wraps data keys through regional Cloud KMS or with a key from a local file. [Key providers](../../crates/key/src/lib.rs)
Local wrapping authenticates the fixed JSON context `["data-key-wrap"]`.
The host reads its provider from the `oauth_encryption` field in its settings file.
Use `gcp` for Cloud KMS or `local` for a key file.
For Cloud KMS, the host reads `oauth_key_name` from its settings.
The name is the environment namespace, `<org>--<env>`, in the `wamn` key ring.
Control selects the same key for each connection in that environment.
For local encryption, control reads the Secret that the host mounts in that environment.
The [environment chart](../../deploy/charts/env/templates/host.yaml) writes that field to the host settings file.
Each host retains at most 1024 unwrapped keys and evicts the least recently used key.
The cache identity includes both `key_id` and `wrapped_key`.
Debug output omits keys and plaintext.

A short transaction reads the current generation, the stored token, and the latest refresh outcome.
A token is due when its expiry is within 60 seconds.
The host claims the lease before a refresh and returns the connection to the pool before it decrypts the token, calls the provider, and encrypts the result.
The lease lasts for the 30-second HTTP request timeout plus a 10-second margin.
A second transaction checks the active generation and exact lease expiry and commits the token and success event while clearing the lease.
A waiting host polls every 50 milliseconds up to its request deadline. It can read the published token or claim a lease that has expired.

On each OAuth2 attempt, `oauth2_token` reads the encrypted token from the project database.
An OAuth API response of 401 or 403 follows the same lease path and permits one fresh token and one retry.
Concurrent refusals reuse a token that another host already refreshed.
If a token request fails before an API call, the host returns `credential-unavailable`.
If a token refresh fails during a retry for the same generation and credential, the host returns the first API response.

The ciphertext encodes a JSON object with `access_token` and `refresh_token` members.
A missing member value is JSON null.

Authorization code needs a published token and uses the refresh-token grant for a due token.
A response without a replacement refresh token keeps the prior value.

A failed fetch records a refresh event and clears the lease in one short transaction, including when no token exists yet.
Hosts wait 30 seconds after a failed refresh of the active generation.
A newer callback token clears the wait.
The latest refresh event supplies `refresh_status` for `connection.get` and the CLI.
Token metadata also includes UTC `expires_at`.

`connection.events` lists retained events for one connection in newest-first order.
Use `next_before` as the next request's `before` value when the response includes a cursor.
The route uses the same project administrator permission as `connection.get`.

The generation transaction deletes tokens for either client credentials type when credentials or `parameters.auth` change.
For authorization code, a change to `parameters.auth` deletes the token.
A secret change alone sets its expiry to negative infinity and preserves its encrypted token bytes.
Every new generation deletes pending authorizations for that connection.
`connection.deactivate` sets the connection inactive and deletes its OAuth rows and credential values in one transaction.
Postgres keeps the credential metadata and generation records.
Control removes rotated credential values when their replacement generation is at least five minutes old.
`connection.activate` creates a new generation and requires a fresh credential unless the authentication type is `none`.
OAuth authorization-code connections must authorize again after activation.

`wamn env deactivate-project` tears down the project deployment and deletes its connection credential values.
The registry keeps the inactive project env and removes its memberships and app connection bindings.
`wamn env apply` marks omitted apps inactive and reactivates them when they return to the env file.

### Control sessions

Every org in `registry.org` has the org audience `urn:wamn:org:<org>`.
The same token serves application and control requests. Login requires active org membership, without an administration grant.
Control reads org and project administration separately from the system database.
Control uses the verified subject UUID for the existing org and project eligibility reads.

### Consistent session access

Sessions and PATs use the same operation permission condition: the caller holds the entry.
Every user session receives the same current authority tests without operation-specific password prompts.
Renewal stays automatic during active use and never extends the absolute login deadline.

Password login liveness belongs to identity. Hosts check token expiry and project identity status during admission.

Server authorization is authoritative. The UI may hide unavailable actions, but the router or host handler always enforces authority.

Every admin write runs in the host. `wamn_app` remains SELECT-only on:

```text
platform."user"
platform.role
platform.user_role
platform.permission
```

No guest component writes an authorization relation. No guest component receives a `wamn_system` connection.

`permission.grant X` requires an active authored role and a grantable operation reference `X`.
It stores one row even if no app serves `X`. A repeat adds no row.
For an application operation, that row grants nothing until an app serves `X`.
One grant covers every app that serves the same reference in the project environment.

`permission.revoke X` deletes that row.

The fixed application-administration operations are **not grantable** to authored roles.

`permission.grant` refuses them.

`admin` receives them because `admin` holds every operation the release serves.

`permission.mine` is the exception: it is readable by any authenticated application session and is not itself an authored permission.

`admin` is the only built-in application role.

A service principal has no user active role, even when it holds an application permission.

Every other role:

- belongs to one project environment;
- starts empty;
- is identified by a role slug;
- contains stable operation references, not package-version-sealed operation ids;
- may contain several directly selected permissions;
- may be held alongside other roles.

A user may hold no application role.

Session roles come from the project database. The access token carries no role selection.

The host caches a PAT caller's roles for `revocation_seconds`.
Role grants and revocations take effect within that time, or on the next call when the value is zero.

## Password enrollment foundation

The [password library](../../crates/identity/src/password.rs) defines password policy. The [identity storage module](../../crates/identity/src/identity/password.rs) authenticates users by password. It stores credentials and updates them during enrollment.
The identity service exposes password HTTP endpoints.

The [login storage library](../../crates/identity/src/identity/password_login.rs) supplies database primitives for renewal and revocation.
The HTTP service and terminal use these primitives for renewal and server-side logout.
Each login binds one user, issuer, and org audience.
Its authentication time and eight-hour absolute deadline remain fixed.
Successful renewal extends the inactivity deadline by 30 minutes, capped at the absolute deadline.

The database stores only canonical digest text for random renewal credentials.
For 30 seconds after first use, the same credential can start another session under the same login.
Each renewal issues a fresh credential and leaves the first use time unchanged.
This also lets anyone with a stolen credential renew during that window and keep renewing with the replacement.
After 30 seconds, reuse revokes the login family, which includes all credentials for that login.
The caller commits that refusal so revocation persists.
Every login and renewal requires an active principal and active membership in the requested org.
Credential rotation, access-token signing and the successful authentication event share one transaction after those tests.
The service returns the access token and renewal credential after the transaction commits.
Access-token expiry cannot exceed the login's absolute deadline.
The caller locks the principal before password verification and keeps that lock through login creation.
Renewal, logout, and password reset use the same principal lock.
Principal disablement revokes its families through a database trigger, so reactivation cannot restore them.

The issuer cannot change a login's principal, audience, authentication time, or absolute deadline.
Writes to stamped tables bind an actor. Password credentials keep row history, and password tokens and renewal credentials keep stamps.
Consumed credentials remain until absolute expiry.
Global request admission removes at most 100 expired families per call, including their credentials.

Enrollment accepts an active, unenrolled user principal and a matching, unexpired invitation.
The library locks that principal, creates its password, consumes outstanding invitations, and writes its success event in one transaction.
Issuance records the authorized operator. Successful enrollment records the invited user.
The existing principal, memberships, and PATs remain unchanged.
The identity issuer has narrow grants for enrollment and authentication.
A restricted database function locks a principal without granting permission to change that principal.

Invitation secrets contain 32 random bytes and expire after 24 hours.
Reset secrets use the same implementation with a separate prefix, reset purpose, and 15-minute expiry.
The database stores their SHA-256 digests as `sha256:` and 64 lowercase hex digits, with an explicit purpose. It never stores the bearer secret.
Password hashes use Argon2id version 19 with 19 MiB, two iterations, a parallelism of one, and independent 16-byte salts.
These parameters meet the [OWASP minimum profile](https://cheatsheetseries.owasp.org/cheatsheets/Password_Storage_Cheat_Sheet.html#argon2id).
One shared worker budget permits two jobs, with no waiting queue, for 38 MiB of Argon2 working memory.
Cancellation retains the permit until the blocking worker ends.
Stored hashes with another cost profile refuse before expensive work starts.

Enrollment requires 15 Unicode characters and accepts at most 1,024 UTF-8 bytes without trimming or normalization.
The identity chart runs two replicas. Each replica limits password requests to eight and HTTPS connections to 128.
Password requests use `wamn_postgres::pool` with eight connections. SQLx flushes pending rollbacks before returning a connection to the pool.
Rotation retains its dedicated database connection and issuer advisory lock.
The web proxy sends password requests to a dedicated HTTPS listener. Its NetworkPolicy allows only the web proxy to reach that listener.
The issuer listener returns 404 for password routes.
Database counters enforce 60-second windows for password requests across replicas.
The limits are 120 requests globally, 20 per source address, and five per account.
Enrollment uses the principal ID for its account counter. Login uses a digest of the normalized email.
The web proxy sends the client address in `X-Forwarded-For`. Identity uses the last address in that header on the dedicated listener and falls back to the TLS peer address if the header is absent.
Refused attempts do not extend the window. Password admission removes counters older than two minutes.
Identity records at most one rate-limit refusal per bucket in each window.
Password requests expire after ten seconds and accept at most 8,192 body bytes.
User management and NATS signing use projected service account tokens with audience `wamn-identity`.
Identity verifies each token through Kubernetes TokenReview.
Identity maps a control token's namespace to its org. The `wamn-control-<org>` service account manages users.
Identity looks up each worker and host token's namespace in `registry.env` and requires an active mapping.
The `wamn-env` service account requests account and user credentials for its environment.
A project operation account can request a recovery JWT for its active project deployment.
The `wamn-host-<org>--<env>` service account can request a scheduler user at `POST /nats/host-user`.
The request body contains only the public key. Identity takes the pod name from TokenReview and refuses a token without it.
The scheduler JWT has no expiry. A restarted container can request another JWT with a fresh key for the same pod.
User management has its own limit of 120 requests per org every 60 seconds.
Identity records the TLS peer address for invitation requests.
`POST /invitations` takes an active member's `principal_id` and requires mail configuration.
Identity sends the invitation link to the stored email address through Resend or writes the mail to the local mail file.
The link uses `https://<org>.<platformDomain>/invite#<principal>:<secret>`.
A successful provider response means accepted for delivery, not confirmed inbox delivery.
The service makes no automatic send retry and reports failed or uncertain sends as unavailable.
Identity commits the invitation or recovery credential before sending mail.
It appends the delivery result in a separate transaction.
If the mail send fails, identity tries to consume the credential before it appends the result.
If the append fails, identity tries to consume any credential that is still valid.

`POST /users` accepts `email` and `display_name`.
It creates the user of the email as `wamn:provisioning`, or reuses the user that has it, and answers 200 with `principal_id` and `enrolled`.
The email folds to lower case and is also the subject. `enrolled` is true when the user has a password.
An email that the identity rules refuse answers 400 with the reason, and a disabled user answers 409.

`POST /users/disable` accepts `principal_id`. Identity locks the principal before it reads committed memberships.
The route returns 404 if the user does not belong to the control org.
Identity enables sign-in if any membership is active. Otherwise it disables the principal and revokes password logins.
The route returns 204 after commit. A reactivated user must sign in again.

`POST /password/enroll` accepts `principal_id`, `invitation`, and `password`.
`POST /password/session` accepts `email`, `password`, and `aud`, set to `urn:wamn:org:<org>`.
It performs one password check and signs one org token. The browser has no environment chooser.
It checks the active user and org membership before signing the token.
Its response contains `sub`, `access_token`, `token_type`, `expires_at`, `renewal_token`, and `login_expires_at`.
The two expiry fields contain Unix seconds. `token_type` is `Bearer`.

`POST /password/renew` accepts `renewal_token` and `aud` and returns the same response fields.
If the response is lost, the client can retry within the same 30-second window.
The client does not automatically replay application requests.

`POST /password/logout` accepts `renewal_token` and `aud` and revokes that login family.
It returns HTTP 204, including when the credential is already unusable.
`POST /password/logout-all` accepts the same fields and requires a currently usable renewal credential.
It revokes all password login families for that user and returns HTTP 204.
Neither operation requires continued application access. Neither revokes PATs.
Previously issued access tokens expire on their own deadline. Logout prevents renewal.

At the web proxy, login and renewal reply with `sub`, `expires_at`, and `login_expires_at`.
`__Host-wamn-session` and `__Host-wamn-renewal` hold the access and renewal tokens and use `HttpOnly`.
Both cookies use `Path=/`, `Secure`, and `SameSite=Strict` and expire at the login deadline.
API admission still enforces the access token's own expiry.

For unsafe requests with a session cookie, including renewal and logout, web accepts one `Sec-Fetch-Site` value of `same-origin` or `none`.
Web refuses any other or repeated value with HTTP 403.
If the header is absent, web requires an HTTPS `Origin` that matches the incoming `Host`.
If both headers are absent, web refuses the request.
Login, enrollment, recovery, and reset always require a same-origin HTTPS `Origin` header.

Web takes the renewal token from its cookie for renewal and logout and sends it to identity in JSON.
Logout clears both cookies with `Max-Age=0`. Identity's `/password/logout-all` takes a renewal token in JSON.
Before forwarding, web removes both cookies.
If the session cookie supplied an access token, web puts it in `Authorization: Bearer`.
An explicit authorization header alongside a session cookie is refused.

`POST /password/recover` requires `email` and `org` and shares the global, source, and account limits.
A missing or invalid org ID returns HTTP 400.
The service checks the account and membership in one transaction.
It issues a reset token and sends mail only for an active user with a password and active membership in the specified active org.
Only the authentication event records the reason for an org refusal.
Identity builds the reset link from the request org and the configured platform domain.
The link uses `https://<org>.<platformDomain>/reset#<secret>`.
After admission, the account-dependent path has a six-second deadline and a fixed response delay.
Known and unknown accounts receive HTTP 202 with `{"status":"if_eligible_email_will_arrive"}`.
That response does not promise delivery. Provider failure does not expose account existence.
The service makes no automatic mail retry.

`POST /password/reset` accepts `email`, `secret`, and `password`.
It requires a matching, unexpired reset credential and the existing password policy.
One transaction replaces the password, consumes outstanding invitation and reset secrets, and revokes all renewal families for that user.
The same transaction records the successful reset.
The service sends a password-change notification after commit and creates no session.
HTTP 200 reports `{"status":"password_reset","notification":"accepted_for_delivery"}` when the provider accepts the notification.
If notification fails, the response reports `"notification":"unavailable"`. The password change remains committed.
Normal login uses the replacement password. Existing PATs retain their separate revocation path.
The web shell uses these endpoints at `/recover` and `/reset#<secret>`, and then opens sign in.
The `wamn` CLI has no recovery command.
For mailbox loss, an authorized administrator updates the existing principal's email through the [operator procedure](../operations/deployment.md#mailbox-loss-recovery).
That transaction consumes outstanding email secrets and revokes renewal families. The user then uses normal recovery at the replacement address.

The issuer never supplies application addresses.

The development environment owns a separate identity process from startup until explicit teardown.
Application builds preserve that process, its identity database, and its signing keys.
This process ownership adds no external identity provider.

Unknown accounts and incorrect passwords receive the same unauthorized response.
Mail configuration enables these routes. The service uses either Resend or a local mail file.
The terminal serializes renewal and preserves the original absolute deadline with both wall-clock and monotonic expiry tests.
It clears credentials before renewal I/O, so failure or cancellation requires another login without retrying a consumed credential.
Logout clears local credentials even when server revocation cannot be confirmed.
Unknown and unenrolled accounts perform the same bounded hashing profile as existing accounts.
Password buffers erase their owned bytes on drop. Diagnostics redact passwords and invitation secrets.

## Session keys

The host and control each use an explicit issuer, HTTPS JWKS address, exact org audience, EdDSA allowlist, and a nonempty CA bundle.
It does not discover endpoints, follow redirects, use ambient proxies, or add ambient trust roots.
Each verifier caches the complete JWKS and refreshes it halfway through its lifetime, even without traffic.
Known keys remain usable during a refresh until they expire. After a failure, the verifier waits one second before retrying while the keys remain fresh.
An unknown key ID triggers a rate-limited refresh from the configured address.

Key freshness is bounded to 300 seconds from request start, including the response's HTTP `Age`.
Each verifier runs one fetch at a time. A request can start a fetch only if at least one second has passed since the last fetch began.
Requests waiting for keys share the same result even if the first request disconnects.
A fetch permits five seconds and 65,536 response bytes.
A stale set refuses authentication even for a previously known key.
Final admission cannot extend freshness after slow permission reads.

When the refresh limit blocks a fetch, the host uses fresh cached keys if available.
If the limit blocks a fetch without fresh cached keys, the host answers 503 `authentication-unavailable`.
A failed fetch also returns 503. In both cases, the host logs a warning without the token.
The host answers 401 `unauthorized` if it rejects a token, including when a fresh key set lacks the token's key ID.

On startup, identity creates the first key and active pointer for a new issuer in one transaction.
Readiness requires that identity can read the public key set.
The public key endpoint stays available while rotation prepares a replacement for a removed key.
During rotation, identity commits the new public key and waits at least 330 seconds before activation.
That interval is the 300-second JWKS cache lifetime plus a 30-second margin.
A transaction lock establishes the stop-signing boundary before retirement.
Public keys remain available for 930 seconds after that boundary.
After emergency removal of the active key, scheduled rotation publishes a replacement if needed.
Rotation activates the replacement once it meets the same 330-second publication delay.
Previously cached keys can still authenticate for their remaining 300-second freshness window.

Private signing keys are encrypted by `wamn-envelope` with the same provider and wrapping key as OAuth tokens.
The identity settings file selects the provider. The local provider reads its wrapping key from `/etc/wamn/oauth/key`.
`identity.session_key.private_key_envelope` stores the packed JSON envelope as bytes: ciphertext, nonce, wrapped key and key id.
The encryption uses the JSON context `["session-key", issuer, public key]`, with the public key as an array of byte values.
Identity encrypts a new key before its transaction begins.
PostgreSQL assigns the key ID after encryption.
Retirement erases that whole column.
Identity reads and decrypts the active key before the login or renewal transaction. Logout requests skip this step.
Inside the transaction, identity holds a shared issuer lock through commit.
Identity signs only if the same key is still active and has no signing cutoff.
If the exchange reaches signing and any of these steps fails, identity answers that signing is unavailable.
The public endpoint exposes only public key material.
The identity service runs signing key rotation on a persisted schedule.
The identity service uses the code default `DEFAULT_KEY_ROTATION` for the interval.
The service calls the existing publish, activate and retire operations.
Replicas serialize rotation with an issuer lock. Restarting a replica does not restart the schedule.
The previous public key stays available for the longest token lifetime plus clock tolerance after its signing cutoff.

The [key cache](../../crates/authentication/src/access_token.rs) and [key owner](../../crates/identity/src/identity/session_keys.rs) define these bounds.

## Operator clients

The [client fields](../../crates/codegen/src/generate/client_fields.rs) describe the input and result fields for publication.
Operation types come from the manifest.
Record links come from declared relations, keys, and compatible reads.
The generator never guesses a record from a field name ending in `_id`.

The HTTP contract uses snake_case member names.
A bounded list returns items under `rows`. A page returns items under `item` beside `next_cursor`.
An `int64` and a `numeric` are strings in TypeScript, because that is what the wire carries and a number loses precision above 2^53.

The [web runtime](../../web/runtime/) uses the API URL that the platform UI supplies.
It builds each request and classifies each reply.
The OpenAPI extension `x-wamn-contract` states who can call the operation and lists its declared refusals.
The browser sends the session cookie and can replace it between calls.
Each read sends a separate GET with `cache: "no-store"` to bypass the browser's HTTP cache.
The browser trusts the platform to enforce the fields inside a reply.
The runtime tests read the cases in `web/runtime/test/classification-cases.json`.

A request type declares writable members, because a caller builds a request and a form library writes into it. A result type keeps its own read only.
Descriptions state no route or navigation. The application decides what to open.

The [platform UI](../../web/platform_ui/README.md) owns the Solid 2 shell for the org console.
Its [package](../../web/platform_ui/package.json) uses wfe components, forms, and generator descriptions.

The [shell](../../web/platform_ui/src/shell.tsx) reuses `web/runtime` for the cookie session and transport.
The console supplies its route table, grouped into sections.
Each screen, route, and action names its operation through a generated route constant.
The shell reads `control.mine` and filters screens and actions by the user's org role and the environments that the user administers in each project.
This filtering controls presentation. The server remains the authority for each request.

The [address owner](../../web/platform_ui/src/address.ts) keeps the audience in the first path segment and the record keys in later segments.
A screen receives the transport, address parameters, query values, permitted actions, `open(path)`, and `close()`.
The shell fills action paths from the address parameters.
Reloading a screen renews its cookie session without browser storage. A screen without a session asks for the password at that address.
The application hostname at `/` uses the org from `/config.json` to sign in. It opens the landing page after sign-in.
A member opens an app from that page. An org administrator can open the org console from the chooser or empty page.

The [page components](../../web/platform_ui/src/page.tsx) wrap dashboards in wfe `Theme` and `DashboardShell` at viewport height.
Sign-in, landing, invitation, recovery, reset, and no-access pages use standalone `EntryPanel` pages.
Unknown or forbidden addresses and missing records use the same standalone layout, with a heading, explanation, and return link.
These pages have no sidebar or breadcrumbs.
An audience with no available screens keeps its dashboard header and links to the landing page.

The [left pane](../../web/platform_ui/src/control-navigation.tsx) follows the hierarchy organization > project > environment.
Its context switcher searches sibling choices and returns to the parent. Expandable groups expose the projects and environments that the caller administers.
The address controls the context across direct links, reloads, and browser history.

The dashboard header carries breadcrumbs, the links that show the current location, and the User menu with Sign out.
[Layout](../../web/platform_ui/src/layout.tsx) renders every breadcrumb as literal ALL CAPS text, including record names.
Identity pages omit breadcrumbs.
Links navigate, and buttons act. [RecordLink and NavigationLink](../../web/platform_ui/src/page.tsx) use native anchors with real addresses and preserve modified clicks.

A table that can grow fills its panel, places its actions in `toolbarActions`, and pages its rows.
The [table screen style](../../web/platform_ui/src/page.css) fills the available space without outer padding.
[Table routes](../../web/platform_ui/src/projects.tsx) use `scroll="content"`.
[Records](../../web/platform_ui/src/records.tsx) supplies wfe `TableView` with toolbar actions and pagination, the controls that select a page of rows.
The project, user, environment, member, and control-project lists request `limit: 25` from their servers.
The application keeps prior cursors for Previous and replaces rows only after a successful request.
A filter change or reload starts a new traversal. Pending requests disable the page controls.
The UI passes `totalRows` only when the server supplies a non-null total. Unknown totals show only the current page number.
Whole-result reference tables retain local paging over their complete arrays.
The shell bootstrap keeps a whole `control.mine` call, and environment lookups by name keep whole calls.
Audience selection opens a single audience automatically only when the first response has no continuation.
[TableView](../../web/wfe/packages/generator/src/TableView.tsx) passes these bindings to the wfe table.

Each column shows one fact. Growing lists appear as counts in parent rows.
[Environment tables](../../web/platform_ui/src/env.tsx) expand read-only reference tables through `rowDetails`, without new routes.
Tables with actions retain their own screens.
Data entry uses a separate form screen. [Create project](../../web/platform_ui/src/projects.tsx) and [Grant membership](../../web/platform_ui/src/membership.tsx) use `FormView`.
Successful submission and Cancel return to the owning table. A refusal leaves the form open with its error.
Modals serve confirmations only, for example when a user [applies a schema](../../web/platform_ui/src/env.tsx).

Inline row actions use icon buttons. Delete and Revoke use the wfe `cross` icon.
The revoke buttons keep the full action label in `aria-label` and `title`.
The [wfe icon](../../web/wfe/packages/components/src/components/Icon.tsx) is decorative, so the button supplies its accessible name.
State toggles keep text, including Activate and Grant org admin in [Users](../../web/platform_ui/src/users.tsx).
Toolbar actions and form buttons also keep text.

[Layout](../../web/platform_ui/src/layout.tsx) binds the accepted audience and page through `defineShell` and `ShellView`.
Its header override keeps the literal ALL CAPS breadcrumbs and User menu without another heading or audience selector.
Its navigation override keeps the organization, project, and environment hierarchy.
An empty audience sets `navigation={false}` to omit the pane and its toggle.
The application owns addresses, permission filtering, and page actions.

The platform UI calls `/wamn_control/...` directly on its current hostname.
Web redirects the management root to `/urn:wamn:org:<org>`.
On an application hostname, web redirects this path and its descendants to the management host.
Both redirects preserve the query and return HTTP 307 with `Cache-Control: no-store`.
Its [deployment](../operations/deployment.md#platform-ui-files) owns the edge routing and the org-only configuration.

A revision-bearing operation needs a declared compatible record read and revision mapping.
Without that mapping, the screen requires ordinary Rust composition and blocks submission.
A user cannot type a revision or obtain a guessed read route.
Query columns come from that query's result descriptors, not a union of model fields.
Generated screens show the [record history](data-access.md#record-history) stamp columns `created_at`, `created_by`, `updated_at`, and `updated_by`.

Fields separately declare whether a property is required and whether its value can be null.
Editors retain `Absent`, `Null`, and `Value` according to those two facts.
Nested and repeated fields retain their declared bounds.
Unsupported input types block submission.
Unknown output types remain display-only and appear as opaque values.

Record screens show the returned `created_by` and `updated_by` IDs.
A display name comes from the application's own SQL, which joins `platform."user".display_name` where it needs a name.
The platform adds no query after the result.
The history view keeps its existing behavior.

The served route supplies its terminal response contract and whole-operation replay guarantee.
A composed route does not inherit replay safety from an inner command.
Unknown replay information grants no retry.
An operation without an HTTP route remains visible as unexposed.
Event handlers do not become operator actions.

The generated web client prepares typed UUID, timestamp, and numeric input.
The invocation layer canonicalizes bytes and does not reinterpret field types.
The current client submits one outer envelope item, while nested repeated fields remain supported.
Cursors remain opaque and reset when filters or sorting change.

A pending command blocks a second submission.
A confirmed refusal without completion keeps the draft editable.
A completed command spends the submission.
A reply that reports partial completion leaves the command's outcome uncertain.
Unknown operation outcomes, malformed responses, and transport failures retain uncertainty about completion.
A 4xx reply with a code in its error object reports a refusal.
The client keeps the other error fields as detail.

Uncertainty belongs to the whole submitted intent.
A later retry refusal does not clear uncertainty from an earlier attempt.
Safe retry uses the captured body, key, time, and expected revision byte-for-byte.
Authorization headers are derived again.
Only the served write-log replay contract permits this retry.
A state command or effectful composition requires a refresh before a new intent.
Abandoning local intent cancels no server work.

The client binds to the served URL, host, and target instance.
A replacement target resets records, revisions, cursors, drafts, and pending state.
Submissions remain blocked until the matching replacement succeeds.
A rebuild that preserves the earlier activation leaves that session usable.
An invalidated session cannot replay old-target mutations against a replacement.
Process restart prevents old responses from reaching the new session.

The generated client contains no endpoint, host, or token.
Development supplies them from the served target.

Labels come from a `label` member on operations and fields in `wamn.k`, optional, defaulting to the field path.

Generated operation components remain the primitive UI. Composite screens may be hand-authored over those generated operations; they do not bypass the operation contracts.

`wamn-control:env/status@0.10.0` returns `users_with_role`, `roles`, and `memberships` as nullable `int32` values. A failed count read returns null without failing the status request.

## Process lifecycle

The host goes ready after it attaches native control.
Each release has its own queue worker and explicit executor scope. Queue liveness follows durable polls and successful lease renewals.
No timer creates a synthetic beat.
An absent first beat fails through the normal silence budget.

On SIGTERM or SIGINT, the host goes unready and keeps serving HTTP for the drain delay.
At drain start, the host refuses new workload starts, schedule ticks, NATS deliveries, and lease recovery.
The host bounds its wait for queue commits before it stops workloads. The host rolls back queue transactions that did not receive permission to commit.
NATS retries unadmitted events within the [delivery limits](platform-services.md#data-change-delivery). The host defers operator stops for resident workloads.
At the end of the delay, the host stops accepting connections and refuses new HTTP requests on existing connections.
The host waits for ingress connections to close and reserves time to stop workloads and clean up the native runtime.
The host stops workloads locally and proceeds to native cleanup without waiting for the operator to send stop requests.
Before native cleanup, the host stops its [capture readings](overview.md#capture-and-write-throttling), also if a workload did not stop. The readings continue until then, because the host accepts writes during the drain delay.
After the workloads stop, the host sends the remaining [topic messages](platform-services.md#when-the-host-sends) during native cleanup, within the same deadline. Its NATS connection stays open for these sends.
If the deadline passes first, the host logs `topic message lost` for each remaining message, with the cause `the host stopped`.
After refusal, the edge closes idle upstream connections within about one renewal period (three seconds by default) plus its cleanup interval.
At the start of drain, the host closes idle PostgreSQL connections for both logins in every project.
Active connections close when their work ends. Requests can acquire fresh connections during drain.
Ingress failure, probe failure, or control failure ends the drain delay and starts failure cleanup.
The process bounds plugin coordination, auxiliary task cleanup, telemetry flush, and final runtime shutdown.
The host starts global plugin cleanup when control shutdown returns, even on error.
If control shutdown reaches the deadline without returning, the host skips global plugin cleanup.
The host logs each failure and returns the first failed phase's error.
If native cleanup finishes, it returns the first error from control shutdown or host stop.
If native cleanup times out, it returns the deadline error even if control shutdown failed.
Upstream ingress stop ends the accept loop without gracefully retiring existing HTTP or HTTPS connections.
It sends no stop-triggered HTTP/1 connection close or HTTP/2 GOAWAY.
The platform edge reuses connections to the host, control, and identity for up to the configured renewal time.
The default is three seconds from the dial. At that age, the edge stops assigning new requests to the connection. Requests already in progress can finish.
An edge that dials just before the Service withdraws a draining host can still send requests until the connection reaches its renewal age.
Endpoint withdrawal must reach every edge node early enough that withdrawal time plus renewal time fits within the host drain delay.
The defaults allow two seconds for withdrawal.
If a kept connection closes, the edge retries a request only if Hyper still holds the whole unsent request.

When the edge needs a new application connection, it always dials first. It sends the request only once, after the dial succeeds.
If the edge finds no address for the application Service in the EndpointSlices, each dial timeout counts toward the three tries.
After three such timeouts, about five seconds, the caller gets HTTP 502. An application of a stopped project gives this answer.
If an address remains, or before the first EndpointSlice list arrives, the edge retries dial timeouts for up to 60 seconds.
At that limit, the caller gets HTTP 504.
The wasmCloud operator can keep a lost host's address in an EndpointSlice until it detects the loss.
The longer retry period lets the replacement host answer.

Queue shutdown bounds its current turn and auxiliary cleanup.
A turn beyond the budget retains the existing durable lease for recovery.
The host sets one deadline for the drain delay, ingress shutdown, and native cleanup.
The budget is `drain_bound_seconds` minus five seconds. The drain bound must be at least the drain delay plus 13 seconds.
An aborted call loses its invocation authority, and native teardown releases its store.
After the lease expires, recovery takes a new lease generation. The old generation cannot complete the run.
The run store refuses a transition of the old generation with `lease-lost`.
The [runtime tests](../operations/running-tests.md#host-and-package-runtime) cover the retained host and package paths.

OpenTelemetry records invocation and effect spans, request timing, and delivery outcomes.
A head sampler decides whether to export a trace at its start.
The existing head sampler decides at the request's entry span, the upstream `handle_http_request`.
The `wamn-host` subscriber (`crates/observability/src/lib.rs`) then creates no other span in an unsampled trace.
It wraps the layers that wash-runtime installs. The wrapper refuses a span while the active OpenTelemetry span is a local, unsampled one.
A refused span reaches no layer, and the tracing registry stores nothing for it. Span call sites, WAMN and upstream, do not make sure of sampling.
An unsampled request therefore creates only its entry span.
A caller's remote trace context does not stop the entry span, so the sampler still makes the decision.
Sampled requests retain their span names, fields, levels, and parent links. Log events remain unchanged, but console lines in an unsampled trace name no span below the entry.
Without a valid context, startup and local tracing keep their existing behavior.
Native dispatch and spawned request tasks carry the entered entry span, so they read the same decision.
Operational logs use INFO.
The edge, hosts, control, control operation Jobs, and identity send traces to the platform OpenTelemetry collector. See [observability](../operations/observability.md).

The [deployment guide](../operations/deployment.md) owns probe ports, grace periods, and rollout commands.
The [native alignment page](native-alignment.md#current-limits) retains the unresolved operator retry and liveness limits.

## Changes

A generated `query` supports changes by default when its model keeps history.
Set `changes = False` to turn off changes for that query.
A model without history cannot set `changes = True`.
To read changes, send `changes: { cursor, limit }` to the same GET route with the same grant.
The response value is `{ rows, next_cursor, complete }`. Each row carries `id`, `row_version` and `deleted`, and a row that is not deleted carries `data`.
The page of such a `query` also carries `cursor`, which starts the next changes read at the page snapshot.
The [guest library](../../packages/crates/guest/src/data_access/changes/id.rs) encodes the model name and a snapshot xmin in a URL-safe base64 cursor.
The statement reads entries from the cursor transaction and uses one snapshot for xmin, xmax, and transaction visibility.
It reads rows below xmin first, then fills remaining page space with visible rows below xmax.
Rows follow transaction and id order, with one change per id.
A cut page below xmin continues after its last transaction and id.
Any returned row at or above xmin sets `next_cursor` to xmin without an id and `complete` to true.
These rows repeat on later calls until xmin advances.
Every list row and change carries the statement's snapshot xmin as `row_version`, from the same value that supplies the cursor.
A deletion carries that snapshot version too.
The int64 wire format uses a decimal string.
The generated client exposes it as `rowVersion`.
A declared revision column remains the write guard for operations that name it.
A changes read needs no revision column.
If a model column is named `row_version`, the list with changes replaces that result member with the snapshot version.
The page cursor still uses the model column when the list sorts by it.
Other operations keep the model column.
The generated collection replaces a held row when the incoming snapshot version is equal or greater, and ignores a lower version.
An empty page keeps its incoming cursor, so an empty result can return 304.
A cursor of another model, or one that does not decode, refuses with `invalid_input` on `cursor`. A cursor whose transaction is at or below the pruning watermark of the history table refuses with `cursor_expired`, because pruning removed a change that the cursor did not see.

### Device ingress

The edge receives [platform calls](edge.md#platform-connection) over its outbound NATS connection.
It opens no web port. The caller ID identifies the user. Only `platform.role` supplies permissions.
The edge runs the matched operation without an ingress guest.
The device sizes its [Wasmtime allocator](../../services/edge/src/serve.rs) for the core modules of four route requests and the device loop.

### Environment placement

One native runtime serves every project of its org and environment.
The environment is the shared execution trust group. Each project is its own data, ownership, and recovery boundary.
The environment chart writes the allowed projects to the host settings file.
Each project has its own database connection configuration, connection reader, and event client certificate.
The host refuses a workload outside that project set before it loads components.
Project preparation retries independently. A failed project or release does not stop another project's queues.

Each application owns its execution objects even when applications use the same manifest digest.
Only verified manifest bytes share a cache. Every load first authorizes the digest against its own project catalog.
Current releases and releases pinned by unfinished runs stay loaded together.
Release preparation and queue execution remain independent.
Authorization reads remain live, so one project cannot set another project's cache lifetime.

Reset and deletion remove only the selected project from the host projection.
They wait for pods that mount that project's configuration to stop before replacing or removing its database.
Other projects remain in the shared host projection. The last project removes the host release.
Lifecycle exclusion uses org and environment. Application locks still include their project and application.
