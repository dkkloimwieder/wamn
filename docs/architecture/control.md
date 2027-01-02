# Native control

`wamn-control` serves the org control routes over native HTTP.
It authenticates org sessions and checks current authority before each operation.
It has no application release, route guest, runtime operator registration, or host heartbeat.
The org chart deploys the `control` image.

Web serves all control routes at `https://mgmt.<org>.<domain>` for every environment in the org.
Application hostnames serve only control routes with `Member` authority.
Web returns HTTP 404 for administration routes and `/oauth/callback` on application hostnames.

Start the service with `wamn-control platform`. Control reads `/etc/wamn/control/settings.json`.
The org chart renders the control settings and mounts the org control login and system database CA.
Control reads the mounted identity CA from `/etc/identity-ca/ca.crt`.
Environment provisioning prepares the worker settings and the environment apply login.
The control database settings take the username from the mounted Secret.
The worker database settings use `wamn-postgres::ConnectionConfig`.
Control checks that its login and CA come from the org namespace and that PostgreSQL assigns the login to the org.
The worker verifies that its apply login, pod namespace, and registry mapping belong to the same environment.

| Field | Meaning |
| --- | --- |
| `org` | Org served by this process |
| `public_origin` | Management origin for control and the environment worker |
| `database`, `apply_database` | Public connection objects for control SQL and worker lifecycle locks |
| `apply_transaction_host` | Worker endpoint for SQL that needs no session state. It uses the port, login, and TLS settings from `apply_database`. |
| `identity_issuer` | Shared identity endpoint for token verification and user administration |
| `nats_url` | Shared in-cluster NATS endpoint |
| `nats_members` | NATS member count from the platform chart |
| `worker_image` | Pinned control image for operation Jobs |
| `chart` | Installed immutable chart reference |
| `registry` | Org origin for package artifacts and application components |
| `platform_registry` | Platform origin for integration components |
| `push_identity` | Optional Google Cloud project ID (`project`) and GKE issuer URL (`cluster_issuer`) for publication |
| `registry_token_metadata` | Use the metadata credential source for registry reads |
| `oci_ca_paths` | Mounted registry trust bundles |
| `oauth_encryption` | Optional envelope encryption configuration |

Control listens on port 8080. The org Service forwards port 80 to the named `http` port on the control pod.
Control derives the JWKS URL and org audience and verifies EdDSA signatures.
Control authenticates native JSON requests before it reads their bodies. It allows 30 seconds to read the headers and 30 seconds to read the body.
The registry provides the environment namespace for Job submission.

An org administrator creates each project through `project.create` before running `wamn env apply`.
Send `POST /wamn_control/project/create` with the project name in the request item value, for example `[{"request_id":"create-fixture","value":{"project":"fixture"}}]`.
The route creates one project for the org. The `env.configure` Job refuses a document that selects an unknown or inactive project.

Control commits grant changes before it copies authority to project databases.
Each grant change advances the authority version for the principal and org.
The system records that version in `identity.project_access_loss` for each project environment where the user lacks access.
A revoke leaves the loss records unchanged in environments where the user keeps access.
Route projection and periodic reconciliation read the authority version under the system membership lock.
They commit the system read before they start a project transaction.
The project transaction skips versions older than the one it already applied.

Control admits integration administration based on current system grants and project status.
An active project can accept these requests in an inactive environment.
An org administrator can use these routes before control copies the grant to the project database.

`GET /wamn_control/app/mine` lists browser apps the caller can open in active environments.
Each entry has `env`, `prod`, `project`, `app`, and the public `url`.
The outcome value includes `default`, which is null when the saved choice has no eligible entry.

`PUT /wamn_control/app/default` takes `project` and `app` in the request item value. Use a null value to clear the choice.
It updates the caller's own org membership and returns an empty object in the outcome value.
If the choice is outside the caller's list, the outcome contains `error.code` set to `not_found` and `error.detail.field` set to `app`.
Control reads and writes the preference through its existing grants. The system reader sees only the membership admission fields.

Control authorizes the target and creates a suspended operation Job.
It puts the request in an immutable ConfigMap owned by the Job, then starts the Job.
If input creation fails, control requests deletion of the suspended Job.
For a journaled command, the ConfigMap also carries the command ID and authenticated actor.
The worker mounts the request and reads applied project configuration from the registry.
The request cannot select an image, command, credential, namespace, or chart path.

Deploy resolves the package, its dependencies, and their bindings under the lifecycle lock.
It reads the manifest of each application and integration image and of the ingress and workflow images pinned in the chart.
After those reads and the workflow checks pass, deploy applies SQL and upgrades the application.
Control reads the current package digest and content revision from the WorkloadDaemonSet.
The rollback worker reads the target package digest and application configuration from the WorkloadDaemonSet in the saved Helm manifest.
Job status is visible only through the authorized target and operation annotations.
Control writes command starts and dispatch refusals or failures to `provisioning.platform_event`. Workers use the apply login to write the result of a command they run.

The project chart creates the `<coordinate>-operation` account for application, schema, and capture-gap operations.
The account stages files from named database Secrets. It manages declared application resources and can upgrade the project and host releases.
Environment apply, compute changes and project deployment removal use `wamn-env`.
Control submits one Job for each application, schema or capture-gap operation.
The Job holds the environment lifecycle lock on its system database session. It runs the SQL, Helm, and reader steps under that lock.
The Job name identifies the operation. The Job records its outcome before it releases the lock.

On failure, committed SQL stays applied.
If the readiness check fails after an application upgrade, `helm::upgrade` rolls back to the previous release.
If the check fails after a first install, it uninstalls the release.
Other completed Helm steps stay applied. The normal retry or rollback procedure applies.

Workers select managed database logins from the project placement and write their ServiceAccount kubeconfig under `/work`.
They fetch the named Secrets in the environment namespace and write the login files and the server's `ca.crt` to `/etc/wamn/db/<login-secret>/` in memory.
Project logins use `tls.crt` and `tls.key` in that directory.
The recovery Job uses PostgreSQL to determine the capture position. It needs no NATS access.

Control starts project maintenance on a 60-second timer and skips missed runs.
For each active project database, control gives [record history and write log pruning](data-access.md#retention-task) five seconds after authority reconciliation.
It gives the write log up to two seconds first. It resumes history pruning from the previous pass.
Control reuses the project connection and binds `wamn:audit-retention` for each pruning transaction.
The [PostgreSQL test](../../crates/env/src/tests/history_retention_live.rs) checks that creation of a history table waits for pruning.

Org admins and project admins of the named environment manage [edge devices](../operations/edge.md#connect-to-the-platform) for that project.
`edge_device.create` takes the device public key. The private key stays on the computer that runs the CLI.
In one project transaction, control creates or reuses the service user, grants roles, revokes earlier tokens and issues a token.
The same transaction creates an `edge` connection with the device name and service user.
It allows only the apps listed in `allowed_apps`, empty by default.
A repeat keeps the connection, its active state and existing permissions and adds the listed apps.
Control commits and closes the connection before it asks identity to sign a NATS login with the same expiry.
It checks the service user again before it returns the token and login.
If a concurrent revoke disables the user, control revokes the key and refuses the request.

`edge_device.list` takes `project` and `env` and returns one row for each `edge` connection, ordered by name.
A row has `name`, `display_name`, `state`, `allowed_apps` and `expires_at`. It has no token and no token prefix.
`state` is `revoked` if the service user is inactive, `inactive` if only the connection is inactive, and `active` for the rest.
`expires_at` is the latest expiry of a token that is not revoked, or null. Revoking a device disables its user and keeps this value.
Control reads all rows in one statement.

To use `connection_app.grant` or `connection_app.revoke` for one device and app name, the caller must administer the device’s project environment.
Both accept repeats and work on inactive edge connections. They refuse other connection types.
Ordinary connection create, change, copy, credential and test routes refuse type `edge`.
Admins can deactivate and activate the connection while the device is active.

`edge_device.revoke` disables the service user and deactivates the connection in one transaction.
A revoked device cannot be activated.
Control commits and closes the connection before it asks identity to revoke the key.
A repeat calls identity again. Control refuses an unknown name.
If identity fails after either commit, run the same command again.

`api_service.create` returns its PAT through the authenticated response.
`wamn create-api-service` saves that response to the selected private file and prints only its principal id.
The response carries the raw token once. The database stores only its hash.
`service_principal.create` and `service_principal.disable` manage local service rows.
`service_principal.disable` refuses device users even when the connection is inactive. Use `edge_device.revoke` for devices.
`pat.issue` and `pat.list` use the given service principal ID.
`pat.issue` refuses device users, also when the connection is inactive. Use `edge_device.create` to renew the login of a device that is not revoked.
`pat.revoke` uses the token prefix and requires an org admin.
Each route takes `project` and `env`. Control reads the project login Secret from the environment namespace.
The system database supplies the platform domain for service email addresses.
Service creation refuses with `platform-domain-unset` if the domain is missing.
Workflow administration also uses server-selected connections and the authenticated principal.
`wamn-env` owns capture-gap recovery and reader lifecycle. Recovery selects the recorded capture role. It accepts no database URL from the CLI.
The platform system schema seeds integration types. Only `wamn platform deploy` can change them.

`wamn` is the user CLI and runs internal bootstrap steps.
Deploy, rollback, status, schema, workflow, and integration administration use authenticated routes.
They require control credentials and have no direct database fallback.
Build, dev and eject stay local.
For a [first infrastructure install](../operations/deployment.md#deployment), run `wamn platform deploy <values> --chart <bundle> --only infrastructure --system-database new`.
To upgrade only infrastructure, omit `--system-database new`.
Use `--only platform` to select the platform chart alone.
If you omit `--only`, the command installs or upgrades both charts.
The service selects the worker image.
Cloud node pool administration belongs to the platform infrastructure tooling.

`wamn env create` provisions the environment boundary. The `env.configure` Job applies the project configuration.
Control refuses application, schema, capture-gap, and environment configuration Jobs in an inactive environment.
The worker repeats this check under the environment lock. It also refuses application, schema and capture-gap operations for an inactive project.
An inactive environment still permits status reads and project deployment removal.
After the last project deletion, an org administrator can reactivate the environment with a recorded project coordinate.

After Control commits the flag, it starts `env.compute` Jobs without waiting for them to finish.
`env.activate` and `env.deactivate` return one Job in `job`.
`project.activate` and `project.deactivate` return one Job in `jobs` for each active environment where the project has a deployment.
They skip inactive environments. If a Job fails to start, the project route returns `job_not_started`.
Control attempts to start the Jobs even if the NATS refresh or a status copy fails.
It is safe to repeat any of the four requests. The worker waits for the environment lock until its task deadline and reads the current flags under that lock.

`env.compute` and `env.refresh` record `env_refresh` events.
For an inactive environment, both tasks stop hosts and their workloads before they pause the CDC readers.
For an active environment, both tasks apply all active project releases from the pinned bundle and registry settings.
These tasks and `env.configure` upgrade the shared host release without inactive projects.
For each inactive project, the worker waits until no host pod mounts its database login. Then it pauses the CDC reader.
The CLI uses the operator's kubeconfig to start and wait for the Job during `wamn env create` and `wamn platform rollout`.
The env worker records the start and result in the platform journal as `wamn:provisioning`.
It records the start after it takes the environment lock.
Only `env.refresh` on an active environment sets the bundle and inputs digests in the same transaction as its success event.
`wamn env create` and `project_env.deactivate` clear both digests at the start. `env.configure` clears them when it reserves the selected projects.
The `env.configure` Job calls the same refresh code for NATS, projects, and the host, and keeps its own `env_apply` journal events.

`env.document` serves `GET /wamn_control/env/document` and requires org administrator authority.
Pass `env` as a JSON string in the query. Control reads the environment in the org that it serves.
The response contains an array with one outcome.
The successful outcome's `value` contains the same environment object that `env.configure` accepts in `document`.
It contains `org`, `env`, `target`, `prod`, `disposable`, `readiness_budget_seconds`, `drain_bound_seconds`, `revocation_seconds`, `host_pods`, `guest_pool_size`, and `projects`.
The default `host_pods` is 1. The default `guest_pool_size` is 16 connections per host pod to each project database.
It also contains `connections` if the environment has connection pins.
Each project contains `name`, `database`, `schema`, and `apps`. The `apps` map lists active applications.

The route uses the same project selection as `configuration::active_applied`.
It includes only active project deployments with applied configuration, in project name order.
If an apply stopped, include the project and all its applications in the next apply to finish it.
If the environment has no active project deployments with applied configuration, the route returns `projects: []`.
If `target_id` is `NULL`, the route uses the only active target. If zero or multiple targets are active, it returns `not_found` for `target`.
If the environment does not exist, the route returns `env_not_found` for `env`.

An org admin runs `wamn env restore ORG/ENV --project PROJECT [--to TIME] [--confirm PROJECT]`.
Use an RFC 3339 time with an offset. Omit `--to` to restore to the end of the archive.
To replace a live database, repeat the project name with `--confirm`.
Control checks org authority again when it records the start of `project_env.restore`.
The CLI waits for the environment Job and prints its result.
The project can be inactive. The Cluster can be absent.

To deactivate a project in an environment, Control sends `project_env.deactivate` to the env worker.
Their Jobs call installer-owned role and database interfaces and then the environment lifecycle owner.
An org administrator can remove the deployment of an inactive project.
A project administrator cannot.
On every environment apply, the worker runs the record history SQL, applies pending project migrations, and reapplies project grants.
Follow the platform SQL migration rules for schema and privilege changes. [Platform SQL migrations](data-access.md#platform-sql-migrations)
CloudNativePG disables the initial database login when it creates the database.
Lifecycle operations use configured restricted connections.

## Registry access

Only the management host serves the command `registry_token.issue`. Its request item has an empty value: `[{"request_id":"issue","value":{}}]`.
An org administrator or an administrator of any project in the org can request access.
Control records the caller and outcome in the platform journal under `registry_token_issue`. It never records the answer.

Without `push_identity`, control returns only `registry` and makes no external request.
On kind, this publishing address is `localhost:5001/org-<org>`.

Only the `gcp` provider with Artifact Registry sets `push_identity`. The org chart then creates the ServiceAccount `<org>/wamn-publish-<org>`.
No pod runs as this account. A Role and RoleBinding let control request tokens for this account alone.
Control asks Kubernetes for a 15-minute token with audience `<project>.svc.id.goog`.
It exchanges that token at `https://sts.googleapis.com/v1/token` using the project and the cluster issuer.
The issuer URL is `https://container.googleapis.com/v1/projects/<project>/locations/<zone>/clusters/<clusterName>`.
Control returns `registry`, `username` (`oauth2accesstoken`), `password` (the access token) and `expires_at`.
Google sets the lifetime of the access token, and `expires_at` reports it.
Control does not use its own Google identity or store the token.
The token exchange remains untested on GKE as of 2027-01-02.
