# Native control

`wamn-control` serves the org control routes over native HTTP.
It authenticates org sessions and checks current authority before each operation.
It has no application release, route guest, runtime operator registration, or host heartbeat.
The org chart deploys the `control` image.

Start the service with `wamn-control --settings /etc/wamn/control/settings.json platform`.
The org chart renders the control settings and mounts the org control login and system database CA.
Environment provisioning prepares the worker settings and the environment apply login.
Both database fields use `wamn-postgres::ConnectionConfig`.
Control verifies that its login belongs to the org namespace.
The worker verifies that its apply login, pod namespace, and registry mapping belong to the same environment.

| Field | Meaning |
| --- | --- |
| `org` | Org served by this process |
| `public_origin` | Public control origin |
| `database`, `apply_database` | Public connection objects for control SQL and worker lifecycle locks |
| `apply_transaction_host` | Worker endpoint for SQL that needs no session state. It uses the port, login, and TLS settings from `apply_database`. |
| `identity_issuer` | Shared identity endpoint for token verification and user administration |
| `nats_url` | Shared in-cluster NATS endpoint |
| `worker_image` | Pinned control image for operation Jobs |
| `chart` | Installed immutable chart reference |
| `registry` | Org origin for package artifacts and application components |
| `platform_registry` | Platform origin for integration components |
| `registry_token_metadata` | Use the metadata credential source for registry reads |
| `oci_ca_paths` | Mounted registry trust bundles |
| `events` | Optional event policy with `stream_replicas` and `dup_window_secs` |
| `oauth_encryption` | Optional envelope encryption configuration |

Control listens on port 8080. The org Service forwards port 80 to the named `http` port on the control pod.
Control derives the JWKS URL and org audience and verifies EdDSA signatures.
The registry provides the environment namespace for Job submission.

`GET /wamn_control/app/mine` lists browser apps the caller can open in active environments.
Each entry has `env`, `prod`, `project`, `app`, and the public `url`.
The outcome value includes `default`, which is null when the saved choice has no eligible entry.

`PUT /wamn_control/app/default` takes `project` and `app` in the request item value. Use a null value to clear the choice.
It updates the caller's own org membership and returns an empty object in the outcome value.
If the choice is outside the caller's list, the outcome contains `error.code` set to `not_found` and `error.detail.field` set to `app`.
Control reads and writes the preference through its existing grants. The system reader sees only the membership admission fields.

Control authorizes the target and submits the operation Jobs.
It puts each request in an immutable ConfigMap owned by its Job. For a journaled command, the ConfigMap also carries the command ID and authenticated actor.
The worker mounts the request and reads applied project configuration from the registry.
The request cannot select an image, command, credential, namespace, or chart path.

Deploy resolves the package closure and bindings under the lifecycle lock.
It reads the manifest of each application and integration image and of the ingress and workflow images pinned in the chart.
After those reads and the workflow checks pass, deploy applies SQL and upgrades the application.
Control reads the current package digest and content revision from the WorkloadDeployment.
Only the rollback worker reads Helm history for the target package and application configuration.
Job status is visible only through the authorized target and operation annotations.
Control writes command starts and dispatch refusals or failures to `provisioning.platform_event`. Workers use the apply login to write the result of a command they run.

The project chart creates the `<coordinate>-operation` account for application, schema, and capture-gap operations.
The account stages files from named database Secrets and manages declared application resources.
Environment apply, project deactivation, and platform schema use `wamn-env`.
Deploy, schema apply, schema reset, and capture-gap recovery and close also have a companion Job under `wamn-env` for project and host chart changes.
The companion holds the environment lifecycle lock through both phases. Each project has a ConfigMap for exchanging requests and replies for the active operation.
The project Job is the operation ID and reports the outcome after its requested environment steps succeed.
On failure, committed SQL and completed Helm steps stay applied. The normal retry or rollback procedure applies.

Workers select managed database logins from the project placement and write their ServiceAccount kubeconfig under `/work`.
They fetch the named Secrets in the environment namespace and write the login files and the server's `ca.crt` to `/etc/wamn/db/<login-secret>/` in memory.
Project logins use `tls.crt` and `tls.key` in that directory.
The recovery Job uses its projected pod token to obtain a NATS JWT. It can read its own project stream and receive replies in its own inbox.

Control starts project maintenance on a 60-second timer and skips missed runs.
For each active project database, control gives [record history and write log pruning](data-access.md#retention-task) five seconds after authority reconciliation.
It gives the write log up to two seconds first. It resumes history pruning from the previous pass.
Control reuses the project connection and binds `wamn:audit-retention` for each pruning transaction.
The [PostgreSQL test](../../crates/env/tests/history_retention_live.rs) checks that creation of a history table waits for pruning.

`api_service.create` returns its PAT through the authenticated response.
`wamn create-api-service` saves that response to the selected private file and prints only its principal id.
The response carries the raw token once. The database stores only its hash.
`service_principal.create` and `service_principal.disable` manage local service rows.
`pat.issue` and `pat.list` use the given service principal ID.
`pat.revoke` uses the token prefix and requires an org admin.
Each route takes `project` and `env` and uses the matching public connection file in the administration directory. The database client reads the three credential files from the named login subdirectory.
The system database supplies the platform domain for service email addresses.
Service creation refuses with `platform-domain-unset` if the domain is missing.
Workflow administration also uses server-selected connections and the authenticated principal.
`wamn-env` owns capture-gap recovery and reader lifecycle. Recovery selects the recorded capture role and obtains a short-lived NATS credential for the project. It accepts no database URL from the CLI.
The platform system schema seeds integration types. Only `wamn platform deploy` can change them.

`wamn` is the user CLI and runs internal bootstrap steps.
Deploy, rollback, status, schema, workflow, and integration administration use authenticated routes.
They require control credentials and have no direct database fallback.
Build, dev and eject stay local.
`wamn platform deploy --only` returns in Epic 10 with the `platform` chart.
Platform schema inspection and apply use `platform.schema` to start a SQL Job and `platform.operation_status` to follow it.
The service selects the worker image.
Cloud node pool administration belongs to the platform infrastructure tooling.

`wamn env create` provisions the environment boundary. The `env.configure` Job applies the project configuration.
To deactivate a project in an environment, Control sends `project_env.deactivate` to the env worker.
Their Jobs call installer-owned role and database interfaces and then the environment lifecycle owner.
The installer runs a separate initial SQL bootstrap only when the baseline is absent and no configuration is recorded.
Its private worker repeats the baseline refusal before DDL. It cannot update an existing baseline.
The environment chart removes the initial bootstrap account's access after successful initialization.
Lifecycle operations and platform SQL use configured restricted connections.
