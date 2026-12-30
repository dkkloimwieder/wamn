# Crate structure

These rules cover the root workspace and the `packages/` workspace. Crate boundaries and `pub(crate)` limit what other crates can use. Code review enforces the rules.

Prefer stock wasmCloud and existing tools. Keep upstream code and charts unmodified. Use one wasmCloud version for the runtime crates and runtime-operator charts.
Pin the runtime-operator image by digest.
The environment chart uses private host templates from the stock chart. Review its rendered objects on upgrades because upstream can move those templates.
Control uses the stock wash-runtime authority parser. Keep that dependency instead of copying the parser. Use the stock host component plugins only for platform-wide capabilities with fixed bindings.

## Roles

| Role | Crates | Dependencies and responsibilities |
| --- | --- | --- |
| Portable | digest, registry, package, role, principal, scalar, routes, identity-protocol, connection-type, component-policy, event, workflow-graph, schema, number-pattern, oci-reference, app, edge-document, envelope, jsonata, guest | Portable crates can link other portable crates. They must link no input or output library. They must never access files or the network. |
| Infrastructure | postgres kernel, kubernetes, kubernetes-client, oci, broker, http-client, storage, gcp-metadata, key, identity-client, log-event, observability | Infrastructure can link portable crates, other infrastructure crates, and its own input or output library. It can hold WAMN identifiers and rules for storage or protocols. It must leave domain decisions and lifecycle steps to domain crates. |
| Runtime domain | engine, plugin, authority, http, blobstore, connection, authentication | Runtime domain crates can call portable, infrastructure, and runtime domain crates directly. They can link SQLx and the host libraries `wash-runtime`, `wasmtime`, `hyper`, and `reqwest`. They own their SQL. |
| Deployment domain | env, platform-install, release, component-admission, build, build-output, codegen, identity | Deployment domain crates can call any crate except a binary. They can link SQLx and own their SQL. The component admission crate also links `wash-runtime`. |
| Binary | Runtime binaries are host, edge, web, and cdc-reader. Deployment binaries are control, cli, identity-service, and xtask. | Binaries set up the process and connect its parts. They can own SQL that only they use. No crate can depend on a binary. |
| App guests | `blob-put`, `device`, `edge-caller`, `edge-repeater`, `fixture`, `fixture-overlay`, `http-page`, `http-request`, `https`, `ingress`, `jsonata-expression`, `label-render`, `modbus`, `netsuite`, `rest-connector`, `rest-consumer-fixture`, `transform`, `wamn-integration`, `workflow-service` | Guest components link only portable libraries and use WIT imports for effects. |
| Tests | `wamn-fixture-package`, `wamn-grant-tests`, `wamn-journey-tests`, `wamn-test-infrastructure` | These packages support tests. The production dependency rule excludes test packages and development dependencies. |

The packages workspace links only portable crates. Runtime binaries and runtime domain crates must have no dependency path to a deployment domain crate. Deployment binaries can link runtime domain crates.
A runtime domain crate holds no module that only deployment binaries use. Keep `wamn_http::wasm_authority`, which reads authorities with the host rules of `wash-runtime`, and `wamn_connection::administration`, which holds its error type.

Among library crates, only infrastructure crates link Kubernetes, OCI, and NATS client libraries directly. Binaries can link these libraries for their own wiring.
`wamn-env` uses the HTTPS client in `wamn-identity-client` to request NATS account and user signing.

The authentication crate owns token checks, authorization reads, route authentication, and project administration. The identity crate owns sessions, passwords, account OAuth, service principals, workload identity, platform identity, logins, and NATS signing. The connection crate owns runtime credential reads and connection OAuth token refresh. The control service owns connection administration.

The control service owns connection health checks and paging for its routes.
The control service owns credential writes and cleanup.
The control and host services share native JSON route handling in `wamn-http`.
`wamn-kubernetes-client` owns the Kubernetes API client.
`wamn-kubernetes` owns Helm, Jobs, and org and environment resources. `wamn-postgres` uses mounted credentials and does not depend on `wamn-kubernetes`.
`wamn-kubernetes` does not depend on `wamn-registry` or `wamn-catalog`. `wamn-oci` uses `oci-client` without depending on `wamn-kubernetes`.
`wamn-role` owns PostgreSQL role names. `wamn-event` owns shared event types. `wamn-connection-type` owns portable connection definitions and runtime type identifiers.
`wamn-oci-reference` owns artifact references and their validation for `wamn-oci` and `wamn-edge`.
`wamn-component-admission` checks component bytes. `wamn-release` checks packages and declarations. `wamn-release`, `wamn-env`, and `wamn-build` have no normal or build dependency on `wamn-engine`.
`wamn-build-output` owns the paths and completion marker that the generator, build, and release crates share.
Keep Wasmtime and `wash-runtime` out of `wamn-app`, `wamn-postgres`, and `wamn-cdc-reader`, including in the shared container build.

## Traits

Use a trait only if one of these conditions applies.

- It has two production implementations.
- A test uses its own implementation.
- It prevents a dependency cycle.
- It keeps Wasmtime and the engine out of a crate that does not need them.

Use a direct call in other cases. Before you remove a trait, name the location of the call that replaces it. Keep `HostPolicy` to prevent a dependency cycle and share the upstream host matching rules.

## SQL and rows

- The Postgres kernel holds SQL for shared database mechanics and persistence conventions. These include transaction identity binding and the migration runner. Keep domain SQL in the runtime domain crate, deployment domain crate, or binary that owns it.
- Keep the SQLite store private in `wamn-edge`.
- Give each logical operation one transaction owner. That owner commits or rolls back the transaction. Helpers can borrow the transaction. The host can keep the transaction across guest callbacks.
- When you replace a transaction trait with direct SQLx calls, keep the existing transaction, lock, cancellation, and commit boundaries.
- Session exchange must keep membership checks, signing, and commit in one transaction. Session renewal must still commit revocation in the same refusal paths.
- Send mail and call HTTP, Kubernetes, or NATS outside database transactions. If the result needs a database write, start a new transaction.
- Bind and read plain values, such as `String`, `Uuid`, or arrays. Use the constructor to make the domain value.
- If you map a record often or the mapping can fail, use a private row struct in the crate that owns the SQL.
- Keep `project_env_key` in shared stores and resource names. A project database holds data for one project environment and needs no column, row policy, or function for that key.
- Bind the caller of a transaction with five transaction-local settings, `wamn.principal_id`, `wamn.role`, `wamn.app`, `wamn.operation` and `wamn.runner`. `wamn_authority.current_identity()` reads them. A login with no caller can resolve its principal through `platform.login_principal`.
- Follow the [guest transaction rules](architecture/data-access.md#operation-references) when you end a guest transaction.
- The database owner owns its `SECURITY DEFINER` functions. Set `search_path` to `pg_catalog`. Grant execute only to the named roles that need each function. Give no grant option.
- `platform."user"` uses a UUID `id` for its primary key, foreign keys, and audit stamps. The issuer and subject pair is unique. Seed the platform and workflow service principals with the schema.
- The host caches a principal's grants for `revocation_seconds` when it authenticates a route call. When the value is zero, each call reads grants from the project database. Inactive roles grant nothing and keep their assignments and permissions. Store inherited administration in the project database. Only inherited grants give users the reserved `admin` role, which user lists indicate with `admin_covered`.
- Keep roles and access lists in runtime data. Derive the permissions from the schema and operations. Applications ship with only the reserved `admin` role.
- Guest SQL logins have no access to the credential metadata, encrypted credential values, or OAuth tables. Use refusal tests and derive grant checks from the role model.
- Control copies current system authority to all project databases in its org on a regular interval. One failed target cannot stop the other copies. Keep authored grants while access lasts. When access ends, disable the retained user row and remove its role assignments. A write reports any incomplete projection. If both services are available, the next copy applies the revoke and the next grant read sees it.
- Reconcile authority from current system state. Do not add a queue, retry record, or status route for these copies.
- Use boolean columns for activity flags. Deactivate orgs, environments, projects, project deployments, applications, roles, and connections. Keep their identity rows.

## Jobs and names

- A crate has one job. Its name fits everything that the crate holds.
- A crate name is singular and in plain words, with the standard short forms `org`, `env` and `app`. A test crate can end in `-tests`.
- A directory name equals the crate name without the `wamn-` prefix. Inside `test-support/`, it also drops the `test-` prefix.
- The members of a workspace live under the directory of that workspace. No member sits inside the directory of another workspace.
- Use `cli` in names for the command-line interface. The CLI binary is `wamn`. The identity service binary is `wamn-identity`. The web binary is `wamn-web`.
- Use singular table names. Use `org`, `env`, and `app` as the standard short forms in code, SQL, and public contracts.

## Code

- Do not copy code. If two crates need the same code, it goes to the crate that owns the job.
- A crate declares no dependency that it does not use. `cargo xtask machete` finds them. An ignore entry carries a comment that gives the reason.
- Pin cargo-machete in `mise.toml`. Run it for both workspaces.
- No public item exists only for tests.
- Preflight calls the production builders for rendered resources. Keep shared Helm execution, wait, and deadline policy in `wamn-kubernetes`.

## Isolation and access

The org controls its environments. The environment shares execution trust. The project owns data, access, and recovery. The host checks application permissions, and Wasm isolates each component.

| Boundary | Owner and resources |
| --- | --- |
| Org | The `<org>` namespace holds control and its system database login Secrets. Control alone spans the environments of its org. |
| Environment | The `<org>--<env>` namespace holds the host group, project databases, CDC readers, certificates, workloads, and credentials. Each environment has its own NATS account, quota, LimitRange, and default-deny NetworkPolicy. |
| Project | Each project database has its own CloudNativePG Cluster, migration owner, backup, and restore. Its limited certificate logins separate migrations, application SQL, platform work, and CDC replication. |
| Platform | The `platform` namespace holds the system Cluster for `registry` and `identity`. Shared operators, NATS, identity, edge, and web are trusted across namespaces. |

Store orgs in `registry.org`. Adding an org changes no shared configuration or pod. Use a separate system login for each org control and each environment worker. Limit each worker to its environment through the login and row policies.
Use the unique `registry.env.namespace` mapping to identify an environment worker after TokenReview. Control and identity read this mapping. Creating an environment changes no platform values and restarts no platform pod.
Use transaction pooling unless the code needs a session for advisory locks, `SET`, or `LISTEN`. Cap connections in the Poolers. Clients wait up to their timeout. The control Pooler defaults to 120 seconds. Both environment worker Poolers default to 900 seconds. Do not cap org or environment counts in configuration.
Keep org control and environment worker passwords out of Helm records. Use client certificates for direct platform and project logins. Use a CA per project and namespaced issuers for trusted platform identities.

Enforce and warn at the `restricted` pod security level in org, environment, `platform`, and `hosts` namespaces. Run as non-root. Set `runAsUser`, `fsGroup`, and seccomp in the pod specification. Disable privilege escalation and drop all capabilities. Preflight rendered objects and check CloudNativePG pods before enforcement.
Share nodes by default. An org can use a dedicated node pool. Keep the stock host user in the pod specification. Journeys collect pod logs without a `hostPath` export.
Store compute limits in `registry.env_quota`. Apply CPU and memory request quotas, a memory limit quota, and the LimitRange at provisioning. Require CPU and memory requests on WAMN pods. Run `wamn env create` to apply quota changes without restarting workloads.

Use the environment account and Role for environment apply and `project_env.deactivate` Jobs. Use the project operation account and Role for deploy, rollback, stop, schema diff, schema apply, schema reset, and capture-gap Jobs.
The operation Job can upgrade the project chart and its environment host. The Job is trusted for the whole environment.
Grant no `pods/exec` to the environment worker. Give it no Ingress rights. The project operation Role names the resources that Helm changes.
Use one Helm storage namespace, `wamn-helm-<org>--<env>`, for each environment. Only Helm release records belong there. Project operation accounts can list those records and write their releases. This access spans projects in that environment.
Scope Secret access by `resourceNames` where possible. WAMN charts grant no Secret watch. Charts name each object's target namespace. Helm uses server-side apply.

The platform chart owns an application admission policy and binding for project operation accounts. It applies to creates and updates in labeled environment namespaces. The policy sets `failurePolicy` to `Fail`. The binding uses `Deny` to reject violations.
The application policy disallows `secretFrom` and `configFrom` in workload deployments. A workload can refer only to its `<release>-http` Service. The Service must be ClusterIP without a selector or external address. The egress rules apply to the NetworkPolicy that the application chart creates. RBAC governs deletes. Use no parameters or project identity data in the policy.
When reviewing a chart upgrade, make sure that the admission refusal test still passes. Run the refusal as the project account through a server-side dry run on kind.

## Routing, identity, and NATS

Use one public application mount at `/<project>/<app>/` for pages, assets, `config.json`, and API. Keep application routes under `/api/` within the mount, including `/api/files`, `/api/flow`, and `/api/health` for native routes. Use `mgmt.<org>.<domain>` for all control routes and the OAuth callback. Reserve `mgmt` as an environment name.
Serve identity on both host types. On application hostnames, serve only control routes with `Member` authority.
Return 404 for `/api/<path>` outside an application mount. Use one URL-safe slug segment for application names, with the project slug rules. Reserve the platform's path prefixes in project names. [Registry identifiers](../crates/registry/src/identifiers.rs) own the reserved names.
Record prod at first environment provisioning and label the namespace. An org can have no prod environment. Prod uses `<org>.<domain>` and other environments use `<env>.<org>.<domain>`.
Web watches Services and Namespaces for routes and checks annotations on application and control Services against the environment namespace and prod label. It translates the public path and sends the application Service DNS name as the upstream Host. Give web no ConfigMap access for route discovery. Retry failed connects only before forwarding the request, with a one-second connect timeout.
Web answers 503 until both initial route lists load. If two Services claim one mount, web uses the first claim in Service name order, then namespace order. Web redirects a mount without its trailing slash with 308.
On kind, the org release owns the wildcard and apex certificate from one local CA issuer. After login at the org address, open the user's default application or offer the applications they can use.

Keep the identity service replaceable by an external provider. Host and control verify RFC 9068 tokens through the configured HTTPS JWKS endpoint and CA. Keep one audience per org for all its environments and control routes. Read grants in the project database.
The provider owns session liveness. Web owns cookies and CSRF checks. Hosts see bearer tokens. Keep project service principals and their PATs in the project database. Use control routes and one adapter for user management. Org control can update a principal only if the principal has at least one membership and all memberships belong to that org. Identity checks control and worker service accounts with TokenReview and requires a registered org. Control checks the owner invitation Job with TokenReview.
Trust `x-forwarded-for` only from configured proxy hops. Use one Argon2 check per login and encrypt signing keys. The platform chart runs two identity replicas. Control checks login eligibility in the system database. Edge depends on identity for user login. The edge design owns any offline session window.
Keep the token, key freshness, cookie, and CSRF contracts in [Request execution](architecture/execution.md#caller-authentication).
Use cert-manager for the identity, NATS, and system database CAs. Distribute their public roots with trust-manager. Keep CA private keys out of Helm release records.

The runtime operator watches all namespaces. Omit the `-host-namespaces` argument. Use one NATS deployment for scheduling and data. Split them only if measurement shows that data traffic delays scheduling.
Use NATS operator JWT mode with the full resolver. Identity pushes signed account JWTs and returns signed user JWTs.
Identity uses the operator root key to sign the operator JWT and every account JWT. Each account key signs its own user JWTs.
Use an account per environment, the `PLATFORM` account, and the system account. Store limits and subject permissions in JWTs, including each user's inbox prefix. Clients use TLS and a credentials file or a JWT with a local user key.
Use the pod name as the runtime ID. Identity checks the pod-bound token and host service account through TokenReview before signing the pod's scheduler user. Limit that user to its host subjects, inbox, and fixed operator replies.
The environment host data user may publish only to [device subjects in its environment](architecture/platform-services.md#events). Create the environment account at environment apply. Org creation makes no NATS calls.
Keep environment limits in the system database and set the JetStream store size in bytes. Reserve storage in a short SQL-only transaction. Refuse reservations beyond capacity and shrinks below current use. Identity retries unpublished revisions. Leave the environment account JWT `data` limit at `-1`. [Events](architecture/platform-services.md#events) details the account limits and defaults.
Identity checks environment limits for changes every 30 seconds. Revocation entries never clear (`wamn-der5n.1`). The stream administration and recovery Jobs make their keys in memory and receive JWTs that expire with the Job.
`project_env.deactivate` revokes project NATS users except the retained reader. Data deletion also revokes the reader. Store public keys for that purpose without private credentials. Environment deactivation revokes all recorded NATS users for that environment. The environment keeps its namespace, account, and streams.
Only the environment worker can obtain a Job-bound stream administration credential for deletion in an active org.
For org deactivation, the CLI stops compute in every environment with applied projects before it closes admission.
It then waits for worker Jobs and looks for remaining host and reader pods.
If admission is already closed, the CLI repeats the inspection without starting worker Jobs.
Org activation opens admission before it restores compute in active environments with applied projects.
The environment worker sets host replicas to zero and pauses the readers through the charts.
It keeps the stored host count, connection limits, application releases, databases, Secrets, publication, and replication slot.
Activation restores hosts, application workloads, and readers from the stored settings.
Each CDC reader has an environment user that can publish its project events and receive its own replies. Recovery users cannot publish or subscribe to any NATS subject. Only the native workflow login of the host and the [logins of edge devices](architecture/edge.md#platform-connection) can publish topic messages. Narrow workload grants to the project's two streams and their subjects. The project chart supplies the publication and reader when deployed models need capture. Pause the reader while a capture gap is open. Use operation Jobs for recovery and close. The capture format and oversize contract are in [Events](architecture/platform-services.md#events). The replication dependency is pinned as described in [Native alignment](architecture/native-alignment.md#postgresql-replication-dependency).

## Deployment and configuration

Install the infrastructure release first. It owns CloudNativePG, Barman Cloud, the system database, and the database inputs for the SQL Job.
Then install the platform release. Helm runs the system SQL hook before it applies the platform resources. Identity creates its first signing key after SQL provisioning. The platform seeds integration types. Org control cannot publish them. Do not run superuser SQL from a developer machine. [Deployment guide](operations/deployment.md)
Use one installation values file with schema validation. The schema validates the Google Cloud project ID, zone, and bucket names. Keep separate provider values files without a key-parity check.
Give each service one rendered settings file for its inputs. Keep constants in code. Deliver host settings through the stock volume mounts and `--settings`. Keep the stock host arguments. The environment chart sets the host HTTP listener and NATS address.
Create the local cluster and registry through xtask. Pin kind by checksum in `mise.toml`. Pin the Kubernetes 1.36 node image by digest in `deploy/kind/kind-config.yaml`. Update the deployment guide when the kind requirement changes.
When changing either pin, cite the upstream checksum or digest in the commit. Run cluster acceptance on a fresh cluster with the pinned versions.
Before moving to Kubernetes 1.37, move to Helm 4.3, cert-manager 1.22, and CloudNativePG 1.31.
Namespace creation belongs to the platform operator. Environment provisioning can complete a partial run on retry. Use one environment YAML file with its projects, applications, and bindings. The file owns desired setup and records each connection pin once. The registry owns the applied configuration, including timing settings and project facts.
Keep cluster-wide namespace creation rights out of the in-cluster services and workers. Environment apply requires a provisioned environment.
Provisioning checks namespace and database name limits. The first SQL Job records the environment and returns its quota and worker login name.
The environment boundary chart uses those values for namespaces, access, quotas, network policies, and worker configuration. It prepares the shared NATS user Secrets before environment apply.
The org Helm storage namespace holds the boundary release. The boundary chart creates the separate environment storage namespace for env and project releases. Both environment namespaces and the default-deny NetworkPolicy survive boundary removal.
Helm serializes installation and upgrades of the boundary release.
Cloud provisioning owns repository read grants.
The operator creates a separate [backup bucket](operations/backup-and-recovery.md#buckets-and-access) for each environment and another for the system database.
Each database service account has object access only in its own bucket.
Helm creates the initial platform and org release namespaces. The infrastructure and org charts apply their labels.
The platform chart supplies identity's envelope encryption settings.

Every Kubernetes object comes from a chart. Rust creates only Jobs and their input ConfigMaps.
Charts own every Secret object. Only the process that creates a credential writes its data.
Keep secret data out of Helm values and templates because Helm stores rendered manifests in its release history.
On kind, the operator supplies the registry pull Secret and the OAuth key Secret.

- Identity writes the `wamn-nats-operator` and `wamn-nats-runtime-operator` Secrets.
- The org SQL Job writes `wamn-control-db`. The environment SQL Job writes `wamn-apply-db`.
- The environment worker writes the NATS user Secrets.

The environment boundary chart owns all NATS user Secrets. The worker can only get and patch them by name.

Use the CLI, control service, and one operation per deployment verb. Control authorizes the deployer for the project. The worker checks the target and package. The worker consumes its input from a Job-owned ConfigMap mount. Do not run a nested Job. Bound the CLI poll.
Each chart owns its persistent resources and uses one upgrade per operation. Org creation uses a second upgrade after the SQL Job publishes the login. Pull a package once per operation and compile KCL once per build. A source deploy builds and publishes once. Publish a finished build without rebuilding it or pulling it back after push. Check migration appends against the previous digest under the same tag. Pin bases by digest.
Use stock `push_component` for components. A package carries two layers, `wamn.json` and the migrations tar. Workers get the org and platform registry origins. The org repository holds published packages and components, including shared artifacts mirrored by digest. The platform repository holds platform and integration components. Before applying SQL, check that all resolved workload images exist.
Open installed package manifests by their recorded digest during deploy and schema reset. Use version tags for explicit inspection. The recorded digest identifies the package that migrated the database. Helm records the serving release.
During environment apply, the worker uses the publication tables saved for the project database instance.
Keep an org's package and component paths under the same registry origin. Publication, control, and the worker use the same path builder. Mirror pinned shared artifacts during package publication.
Apply SQL before code and never reset the database during deploy. Mark the WorkloadDaemonSet with the package digest and content revision. Helm revisions identify cluster releases.
Use `wamn rollback` to roll back an application. The worker holds the environment lifecycle lock and checks enabled workflows before it runs Helm rollback. It reads the package digest and application configuration from the WorkloadDaemonSet in the saved manifest. When a rollback omits a revision, the worker selects the revision before the latest one in Helm history.
Use `helm upgrade --rollback-on-failure` for a failed rollout. Allow the upgrade at most half the remaining Job time. Use Helm rollback for interrupted upgrades and rollbacks. Uninstall interrupted first installs.
Rollback restores code on the migrated schema. The application developer owns schema compatibility and migrates forward if the old code cannot use that schema.
Use bounded named waits for org and project charts. Use the kstatus watcher for the environment and application charts. Wait for the database before SQL. After a successful application upgrade or explicit rollback, check that the WorkloadDaemonSet template carries the selected content and that every desired host runs a ready instance of it.
Skip a separate `helm template` step in deployment. Render the full project values from the project configuration on every update.
Environment apply removes unlisted application releases by their labels and keeps data. Apply projects in file order. Commit the host pod count, the guest pool size and environment timing settings only after apply succeeds. A retry finishes projects left reserved. Keep the applied environment document in the registry. Save each project's database sizing, PostgreSQL settings, CDC public key, and publication tables in the registry before submitting its chart. Environment apply registers the project reader in `registry.event_reader`.
In active environments, `wamn env apply`, `env.compute`, and `env.refresh` apply the PostgreSQL image from the environment's `wamn-platform` ConfigMap.
`wamn env create` and `wamn platform rollout` use `env.refresh` for this update.
The project chart uses `initdb` for a new database and an archive for recovery.
When backup is enabled, the chart creates its ObjectStore and ScheduledBackup.
By default, `project_env.deactivate` pauses the reader and keeps the Cluster, ObjectStore, both project streams, publication and replication slot.
The next apply restarts the same reader Deployment at the retained position.
It removes application access and retains access for the reader, worker and CloudNativePG operator.
The next environment apply reuses the database.
To remove project data and capture, use `wamn env deactivate-project ORG/ENV/PROJECT --data`.

Use [`wamn env restore`](operations/backup-and-recovery.md#restore-one-project-database) for a lost project database or a confirmed replacement of a live database.
Recovery keeps the project instance and database endpoint. It writes to a new archive.
Use a [separate Cluster](operations/backup-and-recovery.md#restore-to-a-separate-cluster) only for manual row repairs.

## Application execution and connections

An application runs as one stock `WorkloadDaemonSet` with one instance on each host pod. The operator pulls components as stock `application/wasm` artifacts. The route guest calls JSON `invoke`. The host dispatches to a deployed target without its own OCI pull or warm list.
Use workload configuration and annotations for cluster deploy. Edge uses `ServingManifest` until its design replaces it.
Deploy supplies the route table in `wamn.http.routes` and the application facts in `wamn.app`. The facts include app coordinates, database schema, serving components, file policy, connection bindings, and the project cache lifetime from `revocation_seconds`. Deploy records visibility, transaction policy, access mode, and idempotency fields for operations. It binds optional plugins from imports and declared connections. Refuse duplicate typed operation names, except palette exports. Refuse two versions of one host interface package.
`Delete` is a distinct application operation type. When the host claims a transactional `Delete`, it sets the known deletion result.
Register native file and workflow routes and `/wamn_control` on the workload's router. Remove those routes on unbind. File routes use no second listener. Control builds its own route set. Sign only the declared signed fields in file results.
Keep operation transactions in the host. `invoke-write` reuses the authenticated caller. The host claims and settles each write request element. Components in a composed operation share the transaction. The guest cannot begin its own operation transaction through the capability.
`wamn:postgres/statements` runs queries in the operation transaction.

Connections belong to one project environment. Store connections and their service principals in the project database. Store integration types and authentication types in the system database. The connection row names its principal.
Connection type, authentication type, and authority are fixed. Changing the authority requires a new connection. Refuse `local_only` connections in cloud environments. Refuse IPv6 literal authorities for Wasm connections.
Resolve a call from its workload binding, connection row and generation, and credential. Read the encrypted project row on a cache miss or after a credential rejection. Reuse no credential past revocation. Hold no database guard across an external call. File delete and expose are the exception. A 401 or 403 invalidates cached HTTP connection facts and causes one fresh read.
File delete and expose use one pooled connection for the file lock and all catalog access. These operations keep the file lock across external calls. Each transaction ends before an external call. Release the lock before returning the connection to the pool.
Keep connection facts and credential payloads in separate caches. For a Wasm integration, `bound.begin()` succeeds only when the connection is active. The call returns no credential. OAuth refresh and callback take the connection lock first when they need both connection and token state. Commit a lease before calling the provider, with no database connection checked out during the call.
Check the exact connection authority at the HTTP boundary. Build the client for each send and pin the selected peer address. Use the invocation deadline and bounded headers and body. Use the stock wash-runtime address policy to refuse private and special cloud addresses. Keep no local address range or allowed-hosts list. Do not add a semaphore for in-flight requests.
Allow declared public egress ports and bound HTTP connection ports to public IPv4. Refuse bindings to another target, duplicate names for different connections, and names that collide with a component. Admit a package component only with its declared connection packages and the node and PostgreSQL capabilities.
Deploy a Wasm integration as a sibling pinned by digest. Set `allowedHosts` to the connection authority and `wamn.integration` to the connection ID. Use the stock linker for the labeled import.
Credentials expose no hint. Keep connection history private to the platform login. `platform.connection_event` records lifecycle, credential changes, authorization, callbacks, and refresh outcomes. Its rows are immutable and retained in full. Each row references its connection. Use the latest refresh row for backoff. Keep tokens, secrets, and OAuth `error_description` out of the rows. Record per-call outcomes in spans.

## Workflows

The graph owns its entry. Derive the host's index columns from the graph when it is authored. Only Request graphs use Response nodes, and every terminating Request path has a Response. The Response sets the status and JSON body. A Request without a Response after 30 seconds times out.
Use graph format 0.3. Reserve the request workflow path prefix at publish. Enabled Request paths are unique in an application. A role grants the permission to call the path. Use the invoker by default or the declared execution role. Admit a durable run before a Request that can write.
Use five-field cron in UTC. The workflow principal runs schedules and admitted Data change workflows under the configured role. Run now is an admin action. It admits a durable run and returns its ID. The admin selects the caller or the workflow role.
Author, enable, disable, and list workflows through the application host. Check enable, deploy, and rollback under the environment lock. Refuse a release that removes a sibling or export used by an enabled graph. Environment apply and `project_env.deactivate` also hold the affected project locks.
Keep run SQL in the host. Each node call carries the run identity and role. A run executes its stored graph against the live release. Keep the implementation and delivery contract in [Request execution](architecture/execution.md#workflows).
Use a durable consumer for an enabled Data change workflow. Start after the last stream sequence before the enable LSN, which is the log position at enable. Filter by entity and operation and discard earlier changes. Acknowledge admitted deliveries. End delivery on permanent refusals. Apply the same [delivery policy](architecture/platform-services.md#data-change-delivery) to workflow admission and private handlers of both types. Stop after 32 failed deliveries.
Application code publishes topic messages through `wamn:topic`. The host or the edge owns the subject, headers and connection. The host sends after commit. Use Data change when a message must not be lost. [Topic messages](architecture/platform-services.md#publish-a-topic-message)
Take back expired leases every 30 seconds. For workflow nodes, default to three attempts for retryable and rate-limited errors.
Workload teardown aborts the service and removes its routes and bindings. An aborted Request fails. A leased run can resume after the lease expires.

## Authored and generated contracts

Author SQL migrations, operation SQL, custom-operation WIT, and `wamn.k`. Keep the SQL templates. SQLx describes the operation statements at build. Keep the describe evidence under `.wamn/describe/` committed and current. A build needs a database when SQL changes and can reuse unchanged outputs.
Keep type declarations in SQL and WIT. Use `wamn.k` for metadata and overrides of derived defaults, including routes, labels, statement declarations, connection bindings, and idempotency fields. Refuse overrides that match no schema or WIT name. Keep equivalent Rust or SQL validation where runtime code takes the same input.
Each statement declares its name, fetch class, and positional bind names. Derive bind types and nullability from WIT. Use SQLx describe for non-null computed binds. A renamed bind takes the input field name in the bind list. An idempotency key names a WIT input field.
The codegen function `set_statement_paths` derives the SQL path from the operation type, operation name, and statement name. It uses `query/<group>/<operation>/<statement>.sql` for projections and `command/<group>/<operation>/<statement>.sql` for other operations.
Use SQLx `"col!"` and `"col?"` aliases for result nullability and SQL casts for result types. SQLx describes JSON aggregates as JSONB. The authored handler converts them to the WIT result type.
The `emit_model` function generates model WIT and Rust bindings from the schema. The `apply_statement_types` function derives custom statement result types from SQLx describe. Use WIT enums for value lists and named types for `id`, `revision`, `uuid`, `numeric`, and `timestamp`. Keep custom-operation WIT authored. Only generated `package.wit` declares the package and version. Development builds rewrite the version there only.
Use `quote` and `prettyplease` for Rust generation. Start the output with `// @generated` and follow wit-bindgen spelling for keywords and dotted names. Use the exact `wit-encoder` version in the root manifest. A labeled world import is one identifier and the only WIT string fragment. Include a comment for it.
Use snake_case for WIT record fields, error codes, enum cases, and flags in JSON. Generate application OpenAPI 3.1 with typed `oas3` structures. Generate native route OpenAPI from the Serde and `schemars` types in `wamn-routes`.
Native Rust request, result, and error types own their serialized shapes. Keep the same field name in SQL, JSON, OpenAPI, and TypeScript. Use that name in filters, sorts, and refusal details. WIT uses the matching kebab-case name.
Shape operation envelopes and changes responses at their boundaries. Keep recursive value conversion independent of those rules.
Show a field label from the OpenAPI `title`. Define native field labels and descriptions on their owning Rust types. Keep screen layout, control selection, visibility, and translations in the UI design.
Pin `@hey-api/openapi-ts` and use only its TypeScript plugin. Use `@wamn/web-runtime` for requests. Follow OpenAPI field names and JSON-encode query values the same way as `readQuery.ts`. Use `readQuery` and `readCache` for reads. Keep synchronization to the server-side changes read.
Keep the platform UI generator in its pnpm build. Write the OpenAPI documents to `packages/target/wamn/platform_ui/`. Write the control types to `src/generated/control`. The local script calls the xtask OpenAPI command. `cargo xtask build-platform` calls the same generator directly before pnpm. The codegen build script writes no output for other tools. Leave the examples in `web/wfe` unchanged.
JSONata transforms declare input and output schemas without examples. The workflow must validate the output against its schema.
