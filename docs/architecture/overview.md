# Architecture overview

WAMN runs application operations as WebAssembly components on wasmCloud.
Applications declare data and operations in `wamn.k`.
Native services own authority, deployment, and external resources. PostgreSQL stores durable platform state.
The [architecture index](README.md) links the contracts for each part.

## Application ownership

The root `Cargo.toml` owns native libraries, services, repository tasks, and native tests.
`packages/Cargo.toml` owns application guests, platform guests, and guest libraries.
Each workspace keeps its members below its own directory. Cargo owns membership, dependencies, features, and targets.

Applications live directly under `packages/apps/<exact-package-id>/`.
Each application keeps its manifest, migrations, authored SQL, component, and browser code together.
`wamn_integration` is an application base package beside its consumers.
Overlays declare exact base versions and digests.

`wamn build` writes generated application output to `packages/target/wamn/<exact-package-id>/`.
Moving source directories does not move this output.
Cargo writes compiled artifacts to `CARGO_TARGET_DIR`.
The platform build publishes shared palette components separately from applications.
[Components](components.md#guest-build-identity) defines guest identity and admission.
[Building](../operations/building.md) owns commands and output formats.

## Directory owners

Each library has one concern.

| Directory | Owner and responsibility |
| --- | --- |
| `crates/codegen` | `wamn-codegen`: authored model, document rules, SQL descriptions, and generated outputs |
| `crates/schema` | `wamn-schema`: normalized catalog records |
| `crates/package` | `wamn-package`: authored declarations, compiled contracts, and package identities |
| `crates/app` | `wamn-app`: application route, delivery, and operation session contracts |
| `crates/routes` | `wamn-routes`: host route contracts and ingress route data |
| `crates/digest` | `wamn-digest`: canonical JSON and SHA-256 identities |
| `crates/scalar` | `wamn-scalar`: scalar formats and SQL value types |
| `crates/number-pattern` | `wamn-number-pattern`: document number pattern parsing |
| `crates/registry` | `wamn-registry`: hierarchy coordinates, resource names, and registry values |
| `crates/release` | `wamn-release`: release plans, package and component declaration checks, publication contracts, and web artifact uploads |
| `crates/component-admission` | `wamn-component-admission`: admission of component bytes |
| `crates/oci` | `wamn-oci`: registry transport, artifact reads, and registry credentials |
| `crates/env` | `wamn-env` owns environment lifecycle, application chart values, package apply, retention, and CDC reader lifecycle and recovery |
| `crates/platform-install` | `wamn-platform-install`: chart installation, system database migrations, and org database provisioning |
| `crates/kubernetes-client` | `wamn-kubernetes-client`: Kubernetes API client |
| `crates/kubernetes` | `wamn-kubernetes`: deployment resources, Helm releases, and Job execution |
| `crates/broker` | `wamn-broker`: NATS connections and event streams |
| `crates/event` | `wamn-event`: event records, source identity, and CDC reader configuration |
| `crates/component-policy` | `wamn-component-policy`: import admission and platform import declarations |
| `crates/build` | `wamn-build`: package and guest builds, overlay and base composition, source publication, and watched deployment |
| `crates/engine` | `wamn-engine`: native loading, dispatch, and the invocation scope registry |
| `crates/workflow-graph` | `wamn-workflow-graph` owns authored graphs, validation, and canonical identity |
| `crates/authority` | `wamn-authority`: shared invocation identity and effect tracing |
| `crates/postgres` | `wamn-postgres`: connection configuration and transport, migration runner, and transaction identity binding |
| `crates/role` | `wamn-role`: PostgreSQL role and login names |
| `crates/plugin` | `wamn-plugin`: host operation transactions, topic messages, workflow runs, and file catalogue access |
| `crates/http` | `wamn-http`: authorized outbound HTTP and OAuth |
| `crates/http-client` | `wamn-http-client`: shared HTTP transport, TLS trust, and request deadlines |
| `crates/envelope` | `wamn-envelope` owns envelope encryption and the wrapping key interface |
| `crates/gcp-metadata` | `wamn-gcp-metadata` reads access tokens and account email from the Google Cloud metadata server |
| `crates/key` | `wamn-key` wraps data keys with a local key or through Cloud KMS |
| `crates/connection` | `wamn-connection`: connection facts, credential reads, OAuth token refresh, invocation context, and bound Wasm import dispatch |
| `crates/connection-type` | `wamn-connection-type`: portable connection definitions and runtime type identifiers |
| `crates/blobstore` | `wamn-blobstore`: connection-authorized file and object storage |
| `crates/storage` | `wamn-storage`: S3 and Google Cloud Storage transport |
| `crates/authentication` | `wamn-authentication`: token verification, route authentication, authorization reads, and project administration |
| `crates/identity` | `wamn-identity`: platform identities, sessions, passwords, and NATS signing |
| `crates/identity-client` | `wamn-identity-client`: HTTPS client for identity administration |
| `crates/identity-protocol` | `wamn-identity-protocol`: identity wire types, credential formats, public key documents, and workload role mappings |
| `crates/principal` | `wamn-principal`: principal identifiers and reserved platform principals |
| `packages/crates/guest` | `wamn-guest`: guest cursors, pages, scalar conversion, operation SQL, topic messages, and document numbering |
| `packages/guests/ingress` | HTTP adaptation and JSON invocation of typed application operations |
| `packages/guests/blob-put` | Palette node that writes one object |
| `crates/jsonata` | `wamn-jsonata`: expression evaluation for the JSONata guest |
| `packages/guests/jsonata-expression` | Palette node that evaluates a JSONata expression |
| `packages/guests/http-page` | Palette node that reads HTTP pages |
| `packages/guests/http-request` | Palette node that makes an HTTP request |
| `packages/guests/label-render` | Palette node that renders label text |
| `packages/integrations/modbus` | Bound Modbus register operations |
| `packages/guests/transform` | Palette node that transforms its input |
| `packages/guests/workflow-service` | Application service that walks workflows and admits runs |
| `services/host` | `wamn-host`: shared environment host for HTTP, workflow lifecycle and workflow dispatch |
| `services/control` | `wamn-control`: org control service and its operation Job worker |
| `services/identity-service` | `wamn-identity-service` (binary `wamn-identity`): session issuer, passwords, user management, and public verification keys |
| `services/web` | `wamn-web`: browser files, runtime configuration, and password proxy |
| `services/edge` | `wamn-edge`: local application host and device loop |
| `services/cdc-reader` | `wamn-cdc-reader`: PostgreSQL change capture and broker acknowledgement |
| `services/cli` | `wamn-cli`: user CLI with binary `wamn` |
| `test-support/infrastructure` | Temporary external resources, HTTP fixtures, and shared test adapters |
| `test-support/grant-tests` | `wamn-grant-tests`: grant refusal tests of every restricted deployed login |
| `test-support/fixture-package` | Platform fixture application paths and inputs |
| `tests/journey-tests` | Tests across services through product commands and routes |
| `xtask` | Repository tasks, build orchestration, and test selection |
| `deploy/charts/infrastructure` | Cluster operators, system PostgreSQL and its backups |
| `deploy/charts/platform` | Shared identity, edge, NATS, database Poolers, and runtime operator |
| `deploy/charts/org` | Org resources |
| `deploy/charts/env-boundary` | Environment namespaces, access, quotas, worker configuration, and NATS user Secrets |
| `deploy/charts/env` | Shared host group for each environment |
| `deploy/charts/project` | Project PostgreSQL Cluster, backups, accounts, certificates, and change capture |
| `deploy/charts/app` | Application release and web selection |
| `deploy/sql` | Platform schemas and shared SQL definitions |
| `deploy/gcp` | Google Cloud deployment inputs |
| `deploy/kind` | Local cluster deployment inputs |
| `web` | Browser runtime, wfe packages, and shared browser tooling |

The host and `wamn-connection` use `wamn-kubernetes-client` for Kubernetes access.
The client decodes Secret responses directly. It omits response text and decoder details from errors and logs.
Secret patches request only metadata in the response.
The control service selects the resources for environment status and the registry credentials for operation Jobs.

## Release identity

The compiler writes route policy and component declarations to the `deploy` section of `wamn.json`.
Publication checks the component bytes and reuses stock wasmCloud images with matching bytes.
It pushes missing images and records the OCI digest of each image.
The top package digest identifies the application content. The package records the exact OCI digest of each base.
The package carries its SQL migrations and history in a separate tar layer.
The HTTP route component calls application components through the host.
Only overlays compose with their pinned bases.


## Environment lifecycle

One YAML file declares the projects, applications, and connection pins of an environment.
Each project sets its database size and backup policy.
With a platform destination, production defaults to daily [backups](../operations/backup-and-recovery.md) with 14 days of retention.
Other environments default to backups off.
The registry stores the applied settings and one version per connection name in the environment.
Helm stores the org release in `wamn-helm-<org>`.
Helm stores host, project, and application releases in `wamn-helm-<org>--<env>`. The environment and project workers can read and write the records in their environment. Projects in the same environment share that access.
The charts place runtime objects in the environment namespace recorded in `registry.env`.
The org chart declares the namespace, base RBAC, and default-deny network policy.
On kind, `wamn env create` installs the environment boundary chart with the quota and container defaults that SQL returns.
The registry stores the environment file's `prod` value at first provisioning.
The chart labels the prod workload namespace after the registry commit.
The environment chart allows traffic for its host group. The project chart allows traffic for its database and change reader.
Each application release adds its integration ports to the host group's public egress. The runtime enforces the authorities on each wasm integration.
The infrastructure chart owns the system PostgreSQL Cluster and its certificates in namespace `platform`.
The platform chart runs the system SQL Job as a Helm hook before it installs or upgrades shared services.
Control and stateless worker SQL use separate PgBouncer transaction Poolers. The environment worker uses its env login on both its transaction Pooler and the session Pooler for lifecycle locks.
Clients check the pooler hostname and TLS certificate against the platform CA.
The project chart owns each project's PostgreSQL Cluster, database, managed logins, backups, and change capture resources.
[Change capture](platform-services.md#events) provides at-least-once delivery without ordering.
Consumers tolerate duplicates and use the system ID, timeline, commit position and row number when they need order.
The environment chart owns the shared host group.
The application chart sets `wamn.package-digest` and `wamn.release-revision` on the WorkloadDaemonSet.
The worker upgrades each project chart once in file order. It upgrades the environment chart after the projects succeed.
Each project keeps its own database authority, connection facts, and loaded release selections.
A workflow run keeps its workflow version and uses the live application workload.
Environment apply and project deactivation check for unfinished application runs.

The control service authenticates each request and selects the operation worker, chart, credentials, and target.
Each apply Job holds the environment advisory lock on a dedicated system database session.
It writes and commits the environment timing settings through the transaction pooler after the host upgrade succeeds.
Workers apply package migrations through SQLx while logged in as the restricted migration role.
Trusted catalog writes use a separate connection.
Control stores encrypted credential values in the project database. Each value belongs to one immutable credential record.
[Native control](control.md) defines the request boundary.
[Deployment](../operations/deployment.md) defines lifecycle ordering, rollback, reset, and deletion.

Development builds and publishes immutable source snapshots, then uses the same authenticated control routes as other deployments.
It uses an installed `kind` platform.
The watcher stops after its current deployment finishes. The deployed release stays available.
[Development loop](../operations/development-loop.md) owns the procedure.

## Execution and authority

A route invokes one component export. A workflow traverses its graph and invokes each selected node through the same host boundary.
The engine dispatches Wasm. The host supplies invocation authority. The host services authorize access to external resources.
A component digest shares code only. It grants no access to another project or environment.
[Execution](execution.md) defines routing, authentication, queues, and service lifecycle.
[Platform services](platform-services.md) defines imports, bindings, credentials, and external effects.
[Data access](data-access.md) defines SQL, transactions, migrations, and record history.
[Edge](edge.md) defines local operation storage and device status.

### Capture and write throttling

Each project starts with an empty PostgreSQL publication, a replication slot and a running reader.
The reader confirms idle progress from PostgreSQL keepalives after all earlier events reach the broker.
Each deployment updates the explicit table list once for the packages that committed.
Only data deletion removes capture. Explicit recovery replaces a lost position.

Each host pod samples the PostgreSQL replication slot for each bound project on a separate platform connection.
It reads `wal_status`, `safe_wal_size` and `max_slot_wal_keep_size` once per second.
The used share is one minus the safe bytes divided by the allowance.
The host refuses no writes through 50% use. The refused share rises linearly to 100% at 75% use.
This leaves a quarter of the allowance for sampling delay, work in progress and other writers.
Set `hostCaptureThrottle` in the platform chart with `startPercent`, `stopPercent` and `intervalMs` to change these defaults.

A missing slot or an unlimited allowance on a healthy slot permits writes.
When `wal_status` is `unreserved`, the throttle refuses every write in scope.
When `wal_status` is `lost`, the throttle refuses no writes because PostgreSQL already lost the replication position.
The reader stops advancing and reports the capture gap.
An operator must start [recovery through control](../operations/backup-and-recovery.md#recover-a-lost-cdc-slot).

The host allows two seconds for each sample, including connection acquisition, even at a one-millisecond interval.
The last value expires after three intervals or two seconds, whichever is longer.
This tolerates two missed samples and gives a slow query time to finish at short intervals.
Until the first successful sample or after expiry, the host assumes full use.

The host accepts or refuses an entire write or delete batch before the first write-log claim and transaction.
It counts each write toward the target share and carries the difference forward to the next batch.
This keeps one retry response per batch without partial commits.
It also limits file uploads, deletion and exposure, and changes to number counters and sequences.
A refusal returns HTTP 503 with `retry`, `error.data.retry_after_ms` and a rounded-up `Retry-After` in seconds.
Reads continue. Triggers and composed operations follow the transaction that calls them.

The owner excluded all workflows from throttling, including authoring, activation, request workflows and manual runs.
Stopping event consumption can fill the stream, block capture and prevent recovery.
A handler or connector that writes captured rows can outrun capture. Its rate depends on event volume and writes per run.

The host cannot throttle writers that use independent connections outside the host. The table gives their expected rates.

| Writer | Reason for independent writes | Expected rate |
| --- | --- | --- |
| Control and worker identity copies | Copy users, roles and authority into each project | On access changes and setup, with reconciliation every minute |
| Control status, service principals and tokens | Administer access without an application workload | Per administrative change, usually infrequent |
| Control connections and OAuth authorizations | Manage external systems, credentials and authorizations | Per connection change or authorization |
| Connector OAuth and connection events | Refresh leases, tokens and outcomes use separate transactions | Per refresh or connection outcome, with bursts during failures |
| Control maintenance | Expire credentials and write logs, prune history and advance its position | Every minute per active project, in batches |
| Project setup and application deployment | Install schemas, migrations, grants, maps and package metadata | Once per setup or deployment, potentially large bursts |
| Worker provisioning, reset and deactivation | Change project access, numbering, schemas and data | Per lifecycle operation, potentially large during resets |
| Capture setup and recovery | Create or repair the publication and replication slot | At project creation or deliberate recovery |

## Registry hierarchy

The hierarchy is org, environment, project, application.
`wamn-registry` defines org, environment, and project coordinates.
`wamn-env` defines `EnvConfiguration` and owns SQL for deployment records, applied configuration, and lifecycle locks.
`wamn-platform-install` owns SQL for system and org setup. Control writes project connection records. `wamn-connection` defines `ConnectionFact` and reads those records for the host.
`registry.env` stores each environment's active flag, disposable setting, target, readiness budget, drain bound, and project fact cache lifetime.
`registry.project` holds org-level project definitions.
`registry.project_env` records whether a project deployment is active and stores its instance suffix. Deactivation keeps the row and removes its explicit memberships. Plain deletion pauses the reader and keeps its replication slot and publication.
Reapplying the project reuses the retained database and resumes the reader at its saved position. After data deletion, apply creates a new database generation.
Applications are releases under those project deployments.
`registry.env_app` stores each app's active flag and client pin.
Web uses the Namespace labels and name to derive each app's public host.
Prod serves at `<org>.<domain>`. An environment without the prod marker serves at `<env>.<org>.<domain>`.
Each app serves under `/<project>/<app>/` on that host. Application hosts serve the member routes for the landing page.
The management host `mgmt.<org>.<domain>` serves all control routes and the console, which finishes OAuth authorizations.
Web sends the app's Service DNS name as the upstream Host.
Environment coordinates contain org and environment.
Project database coordinates also contain the project.
`wamn_registry::OrgId`, `ProjectId`, and `EnvName` own the three coordinate names.
`wamn_registry::ProjectEnvKey` owns composed deployment keys.
Their constructors parse external strings. Internal calls carry the types, and wire formats keep strings.
SQL decoding uses the same constructors and refuses invalid stored values.
The catalog holds no second environment identity table.
Postgres row security restricts each control and apply login to the org encoded by its authenticated login.
Request settings cannot select a different org.

Org and project records have their own active flags.
Org deactivation stops compute in every environment with applied projects before the org refuses new commands and logins.
In that short time, requests can get 503, and a deploy can start hosts again. The command then reports the environment that still has compute.
The org control pod stays up. Activation restores compute only in environments that remain active.
An inactive project refuses admission. Hosts lose its database logins and the worker pauses its CDC reader.
Each application selects both the host group and its project label. No host advertises the inactive project's label, so its applications have no instances.
Other active projects can still serve requests. If no active project remains in the environment, the worker removes the host group.
The project keeps its database, streams, publication, replication slot, application releases and unfinished runs.
Membership and grant records stay available for activation.

## Organization membership and administration

A principal is global. Membership of an org is explicit.
`identity.org_membership` holds one row for each principal and org, and uses a boolean `active` flag.
`user.create` and `user.invite` create or reuse the principal and activate its org membership.
Control refuses a new or reactivated membership if the user belongs to another org, including an inactive membership.
An active member can hold no project access, a membership of environments, application roles, `project-admin`, or `org-admin`.
A valid account with no effective access is not an authentication error.

An org admin administers every environment, project and application in the org.
Each `project-admin` grant names one org, one project and one environment. No project admin grant covers all environments.
A project admin manages applications, connections, memberships and project admin grants in that project environment.
A new environment starts with org admins only.
The system stores each explicit grant in `identity.org_role` or `identity.project_role`.
Projection records inherited administration as an `admin` assignment in each project environment database that the grant covers.
First-owner setup projects the grant into each active project database with an applied configuration.

A user with a retained grant, including an org admin, stays active in every covered project database, even while the project is inactive.
In the project database, `platform.env` stores the combined project and environment status and its org version. Project deactivation leaves user rows unchanged.
Every project database write carries the stamp of an active system user or a user with a row in that database.

Org token issuance requires active org membership.
A revoke removes only the explicit system grant that it names.
Other system grants and ordinary memberships stay.
The `admin` assignment stays while an org or project grant still covers the user.
Inactive org membership grants no access.
Services retain their explicit application roles.

Deactivation removes the user's system grants within that org and marks the org membership inactive.
Projection disables the retained user row in each affected project environment and removes its application roles.
After the membership commits, identity turns off the login and revokes password logins if no active membership remains.
Reactivation restores the org membership and enables sign-in. It restores no grants or revoked logins.
Control calls identity first, then attempts to update the project copies even if identity fails. Retry the same request if either step fails.
Already issued access tokens have a 900-second lifetime. The disabled user cannot renew.

Identity records password, invitation, session and NATS credential decisions in `identity.authentication_event` in the system database.
Platform operators can read the table. Identity can add rows.
The first system migration creates the table.
PostgreSQL refuses row updates and deletions. The system keeps every row.

## Native and cloud boundaries

wasmCloud owns compilation, linking, stores, interruption, and cancellation.
The host and native services share a [diagnostic log format](execution.md#diagnostic-logging).
WAMN retains its publication formats, invocation authority, and resource policies.
[Native alignment](native-alignment.md) records retained implementations and their replacement conditions.

Provider implementations supply registry tokens and object storage through the same platform interfaces.
Google Cloud uses metadata credentials. Local clusters use their declared local resources.
Provider selection does not change application operation contracts.
