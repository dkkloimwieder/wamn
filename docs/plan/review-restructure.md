# wamn review: worktree-restructure

This plan tracks the remaining work on cloud deployment, the inventory app, and workflows. [Repository structure](../structure.md) holds the current rules.

## How to read this document

| Mark | Meaning |
| --- | --- |
| **F** | Read in the code or in the cited upstream source. |
| **I** | Inferred from the code. Not reproduced. Write one focused test before building a larger remedy on it. |
| **Not verified** | Stated by a source that was not read for this document. Read it before relying on it. |

- Nothing in this document was built, run or measured. A test that exists is not a test that passed.
- A rule in this document is decided. It is not a proposal. Where a rule says "future option", nothing is built for it now.
- Do not add a controller, a policy service, a contract language or a general execution framework to carry out any rule here.

## Fixed constraints

- Orgs are separate clients. Org separation comes first.
- Environment separation comes second. Nothing that runs for dev may stop or read prod.
- Weigh cost with every isolation option.
- wamn is greenfield. Breaking changes are acceptable.
- Org and environment settings change without a platform deploy or a platform restart.
- Use stock wasmCloud and upstream mechanisms where they exist. Never patch upstream code and never maintain a copy of upstream code.
- Runs on kind or on GCP need explicit authorization before they start.
- No network call runs while a database transaction is open (standing owner rule, 2026-11-26). A mail send, an HTTP request, a Kubernetes API call or a NATS request happens before the transaction begins or after it ends. Existing code that breaks the rule is a T16 bullet. Code that Epic 4 added and that breaks it is fixed inside Epic 4. In Epic 5, each such place is fixed in the bead that rewrites its function (owner ruling 2026-11-26, question 13 in epic-5-scoping). [Data access](../architecture/data-access.md#inputs-queries-and-transactions) states the rule for the code.
- A change to a name, namespace or wire field also updates every journey that reads it. The reviewer checks those updates (standing owner rule, 2026-11-27). At E5.14, `request_path::another_envs_credential_is_refused` still read the credential Secret from the org namespace after E5.11 moved it to the env namespace. [Build and test](../../CLAUDE.md#build-and-test) records the rule.
- Every cloud resource that holds tenant data, or grants on it, belongs to one boundary and is permissioned where cloud IAM grants natively: an Artifact Registry repository per org (T8), a backup bucket per environment (T7). Only the provisioning command, run by the platform operator, holds cloud IAM administration. It creates these resources and their top-level grants. A tenant account manages only inside a resource of its own boundary. Org and environment separation never rest on IAM conditions inside a shared resource.
- D2-13. The control server and worker stay in one binary (`services/control/src/main.rs::Command`, owner ruling 2026-11-29).
- O-10. Keep `cargo xtask preflight` (`xtask/src/preflight.rs::run`, owner ruling 2026-11-29).
- O-13. On kind, the operator supplies the registry pull Secret (`1469f8741`). If OAuth encryption is local, the operator also supplies the OAuth key Secret. For local encryption, journey setup creates `wamn-oauth` through `xtask/src/journey_cluster.rs::ensure_oauth_key`.

## Order of work

The order of work is in audit.md, section Plan of work.

Every change records: the commit, the owner removed or moved, the interface exercised, the cases that ran, and any claim left untested. A deletion needs a clean build of the affected packages and the relevant existing checks, nothing more.

## 4. Tenancy and security target

See [Isolation and access](../structure.md#isolation-and-access) for the current org and environment boundaries. The findings below track the remaining risks and cloud work.

### Findings and their state in code

| # | Severity | Finding | Target | In code |
| --- | --- | --- | --- | --- |
| 5 | High | The system database is one instance with no backup, and holds the NATS operator root and every account key. | T6 | Open. |
| 6 | High | One backup credential for all orgs (`project/templates/cluster.yaml` ObjectStore). | T7 | Open. |
| 14 | Medium | Guest SQL could replace the caller in `platform.tx_identity` after ending the host transaction. | See the current trust decision in T14. | Closed by C1-01 (`aae9e16ec`). The owner changed the transaction rule on 2026-12-09. |
| 15 | Low | Single-instance project clusters block node drain. | `enablePDB: false` when `instances` is 1. | Open. |

Sound today (F): orgs never share a namespace and `allowSharedHosts: false` is set; default-deny covers ingress and egress in each org namespace; no wildcard or `impersonate` in wamn Roles, with `bind` limited by name; database logins use certificates with one CA per project cluster; TokenReview checks audience, service account and namespace; NATS has one inbox prefix per user and no imports or exports; no cross-org path was found through control; each host pod has its own scheduler user limited to its own subjects (`services/identity-service/src/nats.rs::sign_host_user`); the default data user cannot publish; NATS and Postgres images are pinned by digest.

### T6. System database and key custody

- The system database gets a backup. Production runs more than one instance. During development it runs one.
- Direct NATS signing. Closed in A1 (`1fb3eb34e`). The operator root key stays in the system database and signs the operator JWT and every account JWT. Each account key signs its own user JWTs. Revocation entries never clear (`wamn-der5n.1`).
- Identity is trusted with every key. The key table is encrypted under a cloud KMS key on GCP, and that key outlives the cluster so a restore works.
- System connection budget. Closed in E5.6 (`c3eb6fb6c`) and kept by audit item M-07 (`b9b4c9474`). `deploy/charts/infrastructure/templates/system-database.yaml::spec.postgresql.parameters.max_connections` fixes the limit at 320. `deploy/charts/platform/templates/system-database-poolers.yaml::spec.pgbouncer.parameters` takes the Pooler totals from chart values for reload.

### T7. Backups and files

- No org may read or delete another org's backups, and dev may not reach prod's.
- Target. Postgres pods use GKE Workload Identity Federation to reach the backup bucket without a stored key.
- One backup bucket per environment, with uniform bucket-level access. Each database cluster writes under `<cluster>/wal/`. No managed folders. Each project database is its own cluster, so each prefix belongs to one project in one environment. Managed folders can be added later on the same prefixes with no data move.
- The environment provisioning command creates the environment's bucket. Org and environment separation rest on the bucket boundary, not on IAM conditions inside a shared bucket. The system database backup uses the same mechanism under `platform`. Whether env apply makes any cloud IAM change depends on the grant scope below.
- During provisioning, grant the environment account admin access to its own backup bucket. Decide database pod access separately under the grant scope below.
- Project backup configuration. V2-01 (`e7cd051af`) closed the configuration work. `crates/platform-install/src/env_install.rs::chart_inputs` passes the installation configuration to the environment. `crates/env/src/platform_env.rs::database_values` gives the project chart the endpoint, bucket and Secret name. `crates/env/src/env/chart_values.rs::project_values` leaves `networkPolicy.objectStorage` at its empty default. The operator must allow database pods to reach the backup endpoint. Backup activation stays open for Epic 7 (`wamn-rpneb`, owner ruling 2026-12-01).
- A restore runs as a new cluster `<name>-restore` in the same environment and reads the source prefix in the same bucket. Its access follows the grant scope below.
- R2-01 Helm watcher fix (`1b2b2fa4e`). `crates/kubernetes/src/helm.rs::mutation_arguments` selects `--wait=watcher` for `Wait::DeleteUntil` within the operation Job deadline.
- The pods need an egress rule to the metadata server.
- Run one backup and one restore on GKE. If the plugin path fails, the fallback is a cloud service account and key per environment. On kind, `tests/journey-tests/tests/lifecycle.rs::data_delete_removes_resources_kept_by_plain_delete` observes deletion of the Cluster and certificates.
- With a backup on, a project data delete removes the Cluster and the ObjectStore (R2-01, proven on kind only with a hand-made ObjectStore).
- On GKE, make sure that the CloudNativePG backup sidecar passes the `restricted` pod security policy. The kind run covered the instance, init, join, and Pooler pods. It ran without backups.
- Grant scope (open, Epic 7). The host calls the metadata server at run time for its KMS key (`services/host/src/host.rs`, `wamn_key::from_kms`) (F), so one grant to every service account of the environment namespace would let host pods, which run tenant code, read and write backups. Options: one bucket grant per database cluster account (env apply then makes one binding per project); a separate namespace for the environment's database clusters, with one grant made by the provisioning command; or one shared CloudNativePG service account, if CloudNativePG allows it (Not verified). Decided with the GKE check.
- On kind, backups stay off.

**Files.** Application files go through a blobstore connection, an integration of type `gcs` or `s3` (`crates/connection-type/src/lib.rs::blobstore_v1`) (F).

- The endpoint, bucket, prefix and credential are environment-owned. The author names only an object key. The host keeps every key under the prefix (`crates/blobstore/src/confinement.rs::resolve_key`) (F).
- A connection is private to its project, and each application binds its own connections in the environment file. The host checks the binding before it opens a store (`crates/blobstore/src/files.rs`) (F).
- To keep two projects' files apart, or two applications' files within one project, give each its own connection. Separation rests on cloud IAM only when each connection's credential reaches only its own bucket or prefix. With one shared credential it rests on the host's prefix check.
- The org supplies the bucket and credential. wamn creates none (I). The application developer guide states one connection per separation need, each with its own scoped credential.
- Future option: platform-made file storage by default for every application, with the same pattern as backups.

### T8. Registry and deploy credentials

- Use one repository per org and one shared platform repository. Artifact Registry grants access per project or per repository only. [Deployment and configuration](../structure.md#deployment-and-configuration)
- The caller's machine pushes with a registry token of about 15 minutes, handed out by the org's control service. The deployer holds only a wamn token.
- A registry token cannot be narrowed after it is issued (Credential Access Boundaries exist for Cloud Storage only). So a separate cloud identity per org, with write on that org's repository only, issues it. Control's own identity is not used, because on GCP it also opens the credential encryption key.
- The org's publish identity can read the platform repository, for the mirror of pinned shared artifacts.
- `wamn org create` makes the org's repository and its publish identity. Environment provisioning grants every service account in that namespace read access to both repositories.
- Git-style deploys, when built, use token exchange: CI presents its platform's identity token, identity checks it against trusted issuers per org, and returns a 15-minute wamn token.
- Until then, a deployer uses a PAT with a short expiry and a deploy-only role. Whether a deploy-only role exists is not verified.

### T14. Transaction identity inside a project database

- The owner trusts application code under the [guest transaction rules](../architecture/data-access.md#operation-references).
- Future option, not built: only the host sets the identity, through a definer function with a per-connection secret, and a deferred constraint trigger on `platform.tx_identity` fails any commit the host has not marked finished. Not tested.
- If an unfinished claim survives an early commit, a retry with the same operation, key and input uses the claim's age. It returns `in-progress` through the host call limit plus five seconds. After that it returns `outcome-unknown` (`crates/plugin/src/operation_sql/write_log.rs::unfinished`, `1aa24a080`).

### T15. Host trust and the operator

- A compromised host can report another org's environment in its heartbeat and be given that org's workloads and traffic. The operator copies a host's environment from the heartbeat and places workloads by it (upstream `host_controller.go`, `workload_controller.go::hostEnvironmentFilter`). Per-pod scheduler users do not stop this. This risk is accepted, like shared nodes.
- An operator per org, using the stock `-watch-namespaces` flag, is a per-org setting beside the node pool. It is built and tested when an org needs it. Whether two operators run cleanly in one cluster is not tested.
- Per-pod scheduler users stay. They stop one host taking over another host's id and commands.

### T16. Before any real customer

Each epic defines its own items. [Repository structure](../structure.md) holds the current rules.

- Connection budget (Epic 5, owner ruling 2026-11-26). Closed in E5.6 (`c3eb6fb6c`). The audit kept the fixed database limit and Pooler caps (T6). Before E5.6, a run with a computed `max_connections` of 206 reached about 12 orgs per system database (wamn-44p7o). Identity could not get a connection under parallel journey load (measured on kind, Not verified here). It used direct connections for workload routes and one dedicated connection per replica for JWKS and health.
  - There is no cap on orgs or envs. The Poolers cap the total server connections. A client waits for a free connection, up to a timeout, instead of failing.
  - Code that needs no session uses transaction pooling. Session connections stay only where a session is needed (advisory locks, SET, LISTEN). E5.6 lists each one with file and symbol.
  - Identity is counted at its real use.
  - At E5.14, a kind measurement records how many orgs fit before wait times grow. The result is a capacity fact, not a limit.
    - Kind capacity fact, not a limit (E5.14, measured at 166ecfcd4 with `cargo xtask pooler-capacity`). The kind node has 8 CPUs, and envs use the 10m kind CPU request. Each step loads every org with 4 clients per login on each Pooler for 30 s, with `SELECT pg_sleep(0.02); COMMIT`.
    - Acquire p95 by org count, control: 2.07, 2.05, 2.33, 8.18, 9.37, 67.9 and 111.9 ms at 1, 2, 4, 8, 12, 16 and 24 orgs. Apply-transaction: 2.00, 1.90, 2.40, 37.4, 88.0 ms, then 14.7 s and over 15 s.
    - Up to 4 orgs, both Poolers stay within 2x of their 1-org p95. At 8 orgs both are above 2x.
    - At 8 orgs, apply-transaction had up to 14 clients waiting, 20 active and 0 idle server connections. Its pool size (`maxDbConnections: 20`) is the cause (F).
    - At 8 orgs, control had 0 clients waiting and up to 17 idle server connections, with p95 8.18 ms. Its cause is CPU or the database, not pool size (F). The kind node used 3.46 of 8 cores in that window.
    - Node CPU per step: 0.54, 0.84, 1.50, 3.46, 2.98, 4.72 and 4.15 cores. At 24 orgs, apply-transaction had 32 timeouts at the 15 s request timeout and up to 108 clients waiting.
- One lock per environment. E5.7 (`d000d36e5`) moved NATS account updates to a session advisory lock per issuer, org, and environment. The resolver lookup and KMS run outside the transaction. The resolver push runs after commit under the same lock.
- Connection credential hint. E5.1 (`6d0bdcd6d`) removed the stored hint and its response fields.
- Connection responses (E5.1, `6d0bdcd6d`). `services/control/src/control_route/integration.rs::summary` constructs the wire `ConnectionSummary`.
- Connection parameter schemas. E5.2 (`1958ec397`) made the `api_key`, `oauth2_client_credentials`, `oauth2_authorization_code`, and `aws_sigv4` schemas reject undeclared fields.
- System schema migrations. Closed in A2 (`f1959dbaf`). SQLx tracks separate sequences for the system and project databases.
- Fleet rollout (Epic 7), done. Run `wamn platform rollout` after `wamn platform deploy`. It installs orgs with active environments and uses the recorded bundle digests to resume.
- NATS as a cluster of 3 with three-replica streams (Epic 7, wamn-gdex), done. The Epic 15 NATS outage showed that web lost the application endpoint until the operator placed the application again (`8fe6959fd`). Data-change delivery fails with 409 on nats-server 2.12.15 (issue #8916, fix in nats-server 2.14.11, `wamn-6n6uf`), and `wamn-gdex` stays open until the workflows journey passes.
- A PriorityClass for production environments (Epic 7, deferred until a deployed product). Host pods come from the upstream runtime-operator chart, which exposes no priorityClassName per host group (charts/runtime-operator/templates/runtime/deployment.yaml, v2.13.1).
- Control readiness probe (Epic 7, wamn-ogv6k), done. Control serves `/readyz` after the system schema wait succeeds and the HTTP listener starts.
- CDC reader readiness probe (Epic 7, wamn-der5n.9), done. The `/readyz` probe on port `readiness` returns 200 while the replication session is open.
- Web proxy egress on GKE (Epic 7, owner ruling 2026-11-26). The web proxy's egress policy exists only on kind (`deploy/charts/platform/templates/edge-egress-policy.yaml`, `provider == kind`). On GKE the web proxy has no egress limit. Add a GKE egress policy with the GCP addresses.
- CDC session failure classes (Epic 7, wamn-der5n.8), done. The reader classifies each replication failure by its `ReplicationError` variant.
- Lost connections on kind (Epic 7, wamn-c1zre, owner ruling 2026-11-25). `application_routes_kind` failed in 4 of 9 runs on the Epic 3 bundle: two 503 answers (host pool checkout timeout) and two 401 answers. A probe in the host pod showed TCP timeouts to the project database on port 5432 while DNS, the Service endpoints, the primary's Ready state and the network policies allowed the connection (F). Every one of 16 probe timeouts fell inside a burst of `"Could not receive message" error="netlink receive: no such file or directory"` from kindnet's network policy engine (kindest/kindnetd:v20260528-9350166c, kind v0.32.0) during its nftables syncs (F). The cause is kind's network (I). The 503 is the correct answer to a lost database connection, so the journey gets no retry. Failures occurred at 2 to 6 and at 6 to 10 orgs, so a full cluster is not needed (F). After R9, every netfilter netlink socket in `/proc/net/netlink` and queue 101 in `/proc/net/netfilter/nfnetlink_queue` showed 0 drops and 0 user drops, on a kindnet pod with 0 restarts (F). The kindnet errors are ENOENT ("no such file or directory"), not ENOBUFS, so larger netlink buffers do not help (F). The likely cause is a verdict sent for a packet that is no longer queued, similar to netfilter bug 1766 (kube-network-policies issue 12, kind issue 3713) (I). The fix is outside wamn: a different network policy engine on kind for journeys (for example Cilium or Calico), or a kernel with a fix. At E6.8, `request_path::another_envs_credential_is_refused` failed once: the `env.configure` Job stopped with "identity HTTPS request failed: HTTP Timeout failure". The Job container ran from 05:46:37 to 05:46:43 UTC, and the identity client timeout is 5 s (F, `crates/identity-client/src/lib.rs`). kindnet logged the only two ENOENT lines of that cluster at 05:46:38 (F). Both identity pods were Ready with 0 restarts and logged no error (F). So a lost connection on kind also shows as a Job timeout to identity, and not only as a 503 or a 401 answer from the host (I). The target passed on its one rerun.
- Chart upgrades keep the credentials that processes write. Closed in A3 (`2471de293`). The lifecycle journey reruns env create and the org install, then uses the NATS data user and the org control login.
  - The Secret templates for NATS user credentials (`deploy/charts/env-boundary/templates/nats-user-secrets.yaml`) and the org control login (`deploy/charts/org/templates/provision-org.yaml`) render no data (F). Helm runs with `--server-side=true` (`crates/kubernetes/src/helm.rs`) (F), so an upgrade should keep the keys that the env worker and the SQL Job write (I).
  - The Pooler journey tests that `env create` keeps the SQL worker password on a rerun and when Helm restores the username. It also tests repair when the password key is missing.
  - The lifecycle journey restarts the CDC reader after both chart reruns. It creates a widget through the app and reads that widget's insert event from NATS (wamn-der5n.4).
- A failed signing-key fetch answers 401 (Epic 4). `crates/authentication/src/route_authentication.rs::PlatformRouteAuthenticator::authenticate_session` maps every `verify(token)` error to `unauthorized()` with no log line (F, on main since be8564fe6a). A new host fetches the JWKS on its first session request (`crates/authentication/src/access_token.rs::AccessTokenVerifier::verify`), so a lost fetch answers 401 (I, the probable cause of the two 401 answers above). On a host session route, a failure to fetch the key answers 503 `authentication-unavailable` and logs a warning. The refresh limiter also answers 503. The host writes no `authentication_event` row. An invalid token stays 401 (owner ruling 2026-11-26). The fix forces a host image rebuild.
- Authentication events (Epic 4, owner ruling 2026-11-26). The first system migration creates `identity.authentication_event`, and identity writes it. The rows are immutable: a trigger refuses every UPDATE and DELETE. Retention is full, with no pruning. `event_type` and `outcome` are foreign keys to lookup tables (`code text PRIMARY KEY`, `label text NOT NULL`). The outcome table also has `success boolean`. A row stores the IP address and the attempted email, also for an unknown user. The host does not write it. Its write points, codes, columns, indexes and grants are in the addendum, with the owner rulings of 2026-11-26 on its six questions:
  - Identity writes one row per request, at its final decision. Delivery results are outcomes of that row.
  - A success row is written in the same transaction as the session, credential or password change that it records. A refusal is a bounded best-effort write. Revocation and replay protection never depend on the insert.
  - Identity records only the first global, source or account rate-limit denial per bucket and window.
  - A row records `ip_address`, `ip_source` (`socket` or `forwarded`) and `peer_ip_address`. `attempted_email` is text, with invalid UTF-8 replaced, capped at 512 characters. One `org` column holds the org that the request named, and the outcome says whether it was verified.
  - The two Kubernetes-to-NATS credential exchanges are included.
  - Only platform operators read the table, for now.
  - The replies, the dummy password work and the timing of every route stay as they are.
  - The only exception to the second rule is the two delivery routes, `POST /invitations` and `POST /password/recover` (owner ruling 2026-11-26). The token commits in its own transaction, as before. Identity sends the mail with no transaction open. Then it writes the row (`delivery_accepted` or `delivery_failed`) in its own transaction. If that insert fails, identity consumes the token with the existing cleanup after a failed delivery. A crash between the token commit and the row leaves a token with no row, and the token expires on its own.
- Connection events (Epic 5, owner ruling 2026-11-26). `platform.connection_event` is a project table in `deploy/sql/project/0001_initial.sql`. No such table exists today (F).
  - `event_type` and `outcome` are foreign keys to lookup tables (`code text PRIMARY KEY`, `label text NOT NULL`). The outcome table also has `success boolean`. Every row has a required foreign key to the connection.
  - The rows are immutable: a trigger refuses every UPDATE and DELETE. Retention is full.
  - Rows record activate, deactivate, a credential change, OAuth authorize, the OAuth callback, and every token refresh outcome.
  - The refresh status column goes. The refresh back-off reads the latest refresh row. The ruling names `platform.connection.refresh_status`, but the column is `platform.oauth_token.refresh_status` (F, `deploy/sql/project/0001_initial.sql`). The summary field `refresh_status` reads the latest refresh row (decided under rule 1, no wire change).
  - Project users who may read connections can read its rows, and so can operators.
  - Per-call outcomes are not rows. They are spans, for the durable trace store in Epic 7.
  - A row never holds a token, a secret or an OAuth `error_description`.
  - A success row commits with its SQL change. A row after a remote call commits in its own short transaction. A refusal is a bounded best-effort write, as in Epic 4.
- The trace sampler (Epic 7, durable traces). The platform sets the sampling rate for hosts, control, control operation Jobs, and identity. [Observability](../operations/observability.md)
- Host trace and log export (Epic 7, durable traces). During runs R6 to R9 of wamn-c1zre, the kind collector received only metrics. V2-02 (`d1e6fdb8d`) closed the missing exporter configuration in code. `deploy/charts/env/templates/host.yaml::OTEL_EXPORTER_OTLP_ENDPOINT` points to the collector for the shared providers in `crates/observability/src/lib.rs::initialize`.
- wamn-owned abbreviations (epic not set, owner ruling 2026-11-25). R6 keeps `pat`, `tx_identity`, `auth_type`, `meta`, `ops`, `ref`, `max_`, `cdc` and the `e-` prefix. A later pass decides whether each one becomes a full word.
- R-12 (`46fd5b98f`) removed the `exclusion_diagnostics` example and moved coverage to `crates/codegen/tests/internal/platform_generation.rs::the_generated_update_lists_its_exclusion_constraint`.
- Unused env SQL (found in R6). Closed before the audit by `377c9873f`. That commit removed `crates/env/src/sql.rs::HTTP_ADMITTER_WORKFLOW_COLUMNS`, `HTTP_ADMITTER_SCHEMAS`, five `EXECUTOR_PLATFORM_*` constants and `ensure_platform_group_role_sql`.
- Reserved words as table and column names (epic not set, owner ruling 2026-11-26). The requirement to refuse reserved table names at build time stays open. A2-12 (`41410423a`) closed the model column part in `crates/codegen/src/generate/validation.rs::validate_model`. In R6, the fixture table `app.order` failed in `changes_live` with a syntax error at "order" (F). R6.1 renamed it to `app.customer_order`.
- Stale docs (found in R6). `81ce02119` removed stale test commands from the REST Connector and integration READMEs. V1-04 (`f0713f887`) corrected the Actors section of `docs/architecture/data-access.md` and removed the stale `api_key.key_hash` reference. The history of `platform.pat` includes the prefix and omits the hash (`80aa1d3ca`). Before the audit, `02e9a8e78` deleted the sync-bench README, and `1178c5174` removed `crates/identity/src/identity.rs::has_project_env_membership` and its comment.
- An inactive env gets no status mirror row (epic not set, found in R6). `configure_project` writes no `platform.env` row in an inactive env, so the route authenticator finds no row there (report, unverified).
- The pinned WFE snapshot `web/wfe/examples/platform/snapshot/policy/host_route.rs` still uses `project.inactivate` (F, at 363742ea4).
- The platform UI encodes the env slug `envs` as `%65nvs` in its links (found in R6, implementation report, Not verified here).
- Two platform UI tests failed at 9c5f76d9d and with E4.7 (F). The cookie test in `shell.test.tsx` expected an env audience while `Session` sent the org audience. The member-screen test in `projects.test.tsx` used an inactive project at those revisions (implementation report, causes unverified). The current fixture supplies an active project.
- Network calls inside open database transactions (epic not set, owner rule 2026-11-26). All of these existed before Epic 4, and Epic 4 added none (audit at c95163cc8, transaction audit). Root checked the first two and the identity rows (F). The rest are F in the audit's read. Epic 5 fixes each one in the bead that rewrites its function (owner ruling 2026-11-26): Identity NATS `ensure_env` (E5.7), Control connections (E5.1), Control OAuth and Outbound OAuth (E5.4), Environment configure (E5.11) and Control status (E5.11):
  - Control first owner. Closed by D1-02 (`86438916b`). `services/control/src/control_route/users.rs::first_owner` calls identity before it opens the provisioning transaction and takes the first-owner lock.
  - Control retention. Closed by D2-02 (`4509d2dd9`). `services/control/src/retention.rs::prune_identities` deletes retired credential rows inside its project transaction.
  - Control status: `control_route.rs` set_status writes env status mirrors and reads their login Secrets inside the system transaction. The EnvStatus counts can overlap a login read with an open count transaction. Fixed in E5.11 (4826c2250): the Secrets are read between transactions, and the generations are checked again before the write.
  - Control connections: `control_route/integration.rs` reads the source login for `connection.copy`, and writes, copies and activates credential Secrets, inside the destination project transaction. Fixed in E5.1 (6d0bdcd6d): copy reads its source first, and the Secret version is staged before a short publish transaction.
  - Control OAuth: `oauth_authorization.rs` wraps the PKCE verifier through KMS inside the authorize transaction. The callback exchange does KMS unwrap, a Secret read, the provider token request and KMS wrap inside one transaction. Fixed in E5.1 (6d0bdcd6d) for authorize and in E5.4 (a12248fec) for the callback: every network call runs between SQL transactions.
  - Outbound OAuth: `crates/connection/src/project_connections/oauth.rs::get_token` holds the project transaction and connection lock across KMS and the provider token request. Fixed in E5.4 (a12248fec): no transaction is open across KMS or the provider request. The lease of E5.15 (0488c2172) replaced the session lock.
  - Environment configure: `crates/env/src/env/lifecycle.rs` holds the system transaction across Helm recovery and the host upgrade (600 s Helm timeout). Fixed in E5.6 (c3eb6fb6c) and E5.11 (4826c2250): Helm runs before the SQL transaction.
  - Host workflow enable and disable. Closed by C2-07 and H-01 (`ec85be8bf`). Both functions in `services/host/src/host/workflow/lifecycle.rs::{enable, disable}` make JetStream calls outside the administration transactions.
  - Identity session keys: `crates/identity/src/identity/session_keys.rs` wraps new keys through KMS inside the startup and rotation transactions, and `session_exchange.rs::finish_session` can unwrap the signing key through KMS inside the login and renewal transactions. Fixed by wamn-mhgmf: identity encrypts and decrypts session keys before opening a transaction. It signs inside the exchange transaction after it checks the active key under a shared lock.
  - Identity NATS: `crates/identity/src/identity/nats.rs` bootstrap and `nats_store.rs::ensure_env` call KMS inside their transactions, and `ensure_env` runs the resolver lookup inside its transaction. The push and the delete run after commit (F, `crates/identity/src/identity/nats_store.rs`, `services/identity-service/src/nats.rs`, correction 12). Fixed in E5.7 (d000d36e5) for `ensure_env` and in E5.8 (f3d1a4ce7) for the NATS bootstrap, which inserts its keys conflict-safe.
  - Ingress reads, keyed writes, and workflow operation nodes keep a project transaction open during guest execution. The guest can call bound HTTP or the object store (`crates/plugin/src/operation.rs`, `operation_sql`). Bound HTTP reads credentials from encrypted project database rows through `crates/connection/src/connection_credentials.rs::read_encrypted_credential` (`4509d2dd9`). Owner rulings 2026-11-15 and 2026-11-26: no external call inside a database transaction is a developer practice for application code. It is documented, not enforced. A completed remote effect can persist after SQL rolls back.
- Late NATS resolver writes (epic not set, found in Epic 5). `services/identity-service/src/nats.rs::State::resolver_request` can time out before a stock resolver write lands, so a write can still land after identity reports a failure (implementation report, Not verified here). Preventing it needs a revision check in the resolver (nats-server v2.12.15 `server/accounts.go`).
- Test-only lifecycle lock API (found in Epic 5). Closed before the audit by `377c9873f`. That commit removed `crates/env/src/registry/lifecycle_lock.rs::LifecycleLock::{acquire_app, acquire_shared}`. Production takes the exclusive lock in `LifecycleLock::acquire_env`.
- Journey package in the ordinary test run (epic not set, found in Epic 5). `cargo xtask test-changes` prints an ignored-test command for `wamn-journey-tests` and every other selected package. Route it to the authorized kind stage.
- Worker update on org memberships (found in Epic 5). Closed by the owner on 2026-12-13. See [accepted risks in the threat model](#accepted-risks).
- Inactive org logins at the Pooler (found in Epic 5). Closed by `wamn-s5pox` (owner ruling 2026-12-13). No separate change to database roles. `deploy/sql/system-pooler-auth.sql::lookup_login` still accepts valid logins for an inactive org.
  - Only control pods in org namespaces can reach the control Pooler. Only worker pods in org workload namespaces can reach the worker Pooler (`deploy/charts/platform/templates/network-policies.yaml`). Deactivation waits for worker Jobs to finish. The org control pod stays (`deploy/charts/org/templates/control.yaml`).
  - For an inactive org, `registry.login_org()` returns NULL. Row policies hide the org's rows from the control login (`deploy/sql/system/0001_initial.sql`). It can still read shared data such as `registry.meta.platform_domain` and integration types (`deploy/sql/control-grants.sql`).
- Journey observer key (epic not set, found in Epic 5). `xtask/src/journey_cluster.rs::create_observer` reads the system database admin key on the developer machine for test setup (implementation report, Not verified here). Move it to a platform Job.
- OAuth refresh lease (Epic 5, owner ruling 2026-11-27). Closed by E5.15 (0488c2172). A refresh or a callback claims `platform.oauth_token.refresh_lease_until` in one committed update, calls the provider with no transaction open, no lock held and no database connection checked out, and stores the token only under the live claimed lease. The session advisory lock is gone.
- Control env lock through the transaction Pooler (wamn-qvzyz, owner ruling 2026-11-28). Closed by 30867546b. E5.6 (c3eb6fb6c) moved the `control` Pooler to transaction mode, while control still took a session advisory lock for a connection write and released it in a later statement (F, `services/control/src/control_route/integration.rs::integration_administration_in`). The release could run on another backend, so the lock could stay held. Later connection writes then answered `deployment_in_progress`, and `request_path` failed on it on kind (F, 3 of 3 runs at e9f4e3c82). Control takes the env lock with `wamn_postgres::ENV_TRANSACTION_LOCK_SQL` in the project database transaction that writes the connection. If a worker holds that lock, the write returns `deployment_in_progress`. Control runs no session-scoped statement on the system database.
- The HTTP transport reads OAuth tokens through the project database.
- Deactivation stops compute (epic `wamn-s5pox`, owner ruling 2026-11-27). Deactivating an env stops its hosts, application workloads and CDC readers. Deactivating an org stops them in every env.
  - Control refuses deploy, schema, rollback and other worker tasks before a Job starts. Activation and deletion remain available in an inactive env. Control refuses every command in an inactive org, because its login reads no org rows then. Activate the org before you delete data in it.
  - Chart values set pod counts to zero. Namespaces, databases, streams, the NATS account, Secrets, publications and capture positions stay. Activation restores the stored counts and readers resume at the same positions. Org activation leaves independently inactive envs at zero.
  - A plain project delete also takes the reader to zero. It keeps the reader credential, publication and capture position. A later apply resumes capture there. Only a delete with `--data` removes the database. The separate `project.deactivate` command across all envs stays outside this epic (`wamn-sl4zc`).
  - The kind journeys use a 10m default CPU request, because the journeys never delete their orgs or envs and the 100m default filled the 8-CPU kind node at E5.14 (F, "0/1 nodes are available: 1 Insufficient cpu").
- Runtime operator start order (epic not set, found in Epic 5). The runtime operator exits when NATS is unreachable at startup ("unable to create runtime operator: transport error: dial tcp 10.96.24.17:4222: i/o timeout") and recovers after a restart (F, 3 restarts at E5.14, the previous container log is in the E5.14 evidence). No upstream change. Either order the install so that NATS is Ready first, or accept the restarts.
- A test tool runs once against a real target before it lands (standing owner rule, 2026-11-27). At E5.14, `cargo xtask pooler-capacity` landed without a run on kind. `show_pools` called `psql -Xtw --csv`, and `-t` drops the CSV header, so every snapshot failed with "missing field `database`" (F, 871d1d96d). [Build and test](../../CLAUDE.md#build-and-test) records the rule.
- Guest pins in root checks (epic not set, owner ruling 2026-11-26). The root checks that developers run do not build guests against their pin files, so a router change can land with a stale pin (E4.7, 33532cfc6). Add the pin check to the root checks.
- The stock runtime-operator Service targets a port named `https` that its Deployment does not declare (`runtime-operator/templates/operator/service.yaml`) (epic not set, found in Epic 4, implementation report, Not verified here). No caller uses that Service today.
- Stale NetSuite test docs (found in E6.5). Closed in `2c93a8ca6`. The audit removed `packages/integrations/netsuite/README.md::Kind fixture` because it named the absent `env_apply_kind` target.
- Platform UI test failures at E5.1, E5.4, and d9d724dcb (F). The member-screen test in `projects.test.tsx` failed to find Alex. The cookie test in `shell.test.tsx` also failed. Root checks did not report either failure. E6.4 fixed the cookie test. The member-screen test passed in the audit run.
- Saved data in the platform UI (found in E6.4). Closed by S-03 (`59ce0c4a6`). The audit removed session and permission storage from `web/platform_ui/src/shell.tsx::Session`.
- A rewritten migration moves the package version (standing owner rule, 2026-11-28). A package whose published migration is rewritten in place moves its version in the same commit. A publish under an existing tag runs the append check, and a new tag has none (F, `crates/release/src/release_package.rs::push_package`, `crates/release/src/release_package/plan.rs::validate_append`). Precedent: 42f318cfe. The stamp-key baselines of 3e2cfa72e moved no version, and `wamn deploy` refused them on kind with "changed migration migrations/0001_initial.sql" (F, wamn-2fdt5).
- Host shutdown (X5). With `hostNamespaces: []` and `-host-namespaces=` in the platform values, the operator sends no stop to a deleted host pod. The kind run reported a drain of about 300 seconds and exit status 1 (`8fe6959fd`). Design the fix separately. Keep environment namespaces out of platform values so that a new environment needs no platform change.
- GKE network enforcement. Create the next cluster with Dataplane V2 so that it enforces NetworkPolicy from the start. Record the creation command in [Google Cloud](../operations/gcp.md).
- Org TLS on GCP (Epic 7). Provision a certificate per org in Google Cloud Certificate Manager. Add certificate map entries for `<org>.<domain>` and `*.<org>.<domain>`.
- wasmCloud upgrade behavior. Make sure that the runtime binds a plugin for an unused `hostInterfaces` entry. Make sure that a service retries within its restart budget if it fails to register ingress after a restart.
- NATS store growth. Find out whether NATS 2.12 can increase the store size through a reload.

## 5. Threat model

In scope: the host, control, identity, the web proxy, the CDC reader, the six charts, and NATS and Postgres as wamn configures them. Out of scope: the edge device, `wamn dev`, and wasmCloud's own sandbox.

The CDC reader can publish project events and receive its own replies. It cannot read stream information or stored messages.
A compromised reader can publish duplicate or out-of-order events. Consumers cannot infer completeness from stream sequence or the highest event position.
Recovery trusts only the PostgreSQL position or the registration time.
See [change capture permissions](../architecture/platform-services.md#change-capture-permissions) for the reader and recovery credentials.

### Trust decisions

| Question | Answer |
| --- | --- |
| Is component code hostile to other projects of its environment? | No. Projects of one environment trust each other at run time. Inside a project, the host stops guest SQL when the transaction ID changes (T14). |
| Are orgs hostile to each other at the node? | Yes. Pod security on every tenant namespace. Nodes shared by default, a node pool per org as a setting. |
| Is a host pod inside the control-plane trust? | No. Publish rights are narrowed. The false heartbeat is accepted by default. An operator per org is a setting. |
| Is identity the one point of trust for every key? | Yes. A backup, more than one instance in production, and a KMS key that outlives the cluster. |
| Is the environment a Kubernetes boundary? | Yes. A namespace per org and environment. |

### Security goals

| # | Goal | Today | After the rules | How to check |
| --- | --- | --- | --- | --- |
| 1 | No service account of org A reads or writes an object of org B. | Yes | Yes | `kubectl auth can-i` for every org account against another org's namespaces, and the NetworkPolicy refusal test. |
| 2 | No pod in a tenant namespace runs privileged or mounts a host path. | Yes. Org and environment namespaces enforce `restricted` pod security. | Yes | A server-side dry run of a privileged pod is refused. |
| 3 | No credential of org A opens a database, stream, backup or package of org B. | Database and stream yes. Backup and registry no. | Yes | Use org A's backup and pull credentials against org B's folder and repository. |
| 4 | Only the runtime operator publishes on `runtime.host.>`. | Yes, except each host's own ready subject. | Same | Publish with one host's creds on another host's subject and expect a permission error. |
| 5 | Nothing that runs for dev reads a prod Secret or prod data of the same org. | Worker database logins and Kubernetes accounts are scoped to one environment. Project databases and NATS accounts are separate. | Yes. Control still spans the org's environments. | `kubectl auth can-i get secret` as the account a dev deploy runs under. |
| 6 | A component reaches only its own project's database and stream. | Yes | Yes, resting on the deploy code. | A component importing plain jetstream reads another project's stream and is refused. |
| 7 | Every committed row is attributed to the caller the host authenticated. | No | No, inside one project database. | Not checked. |
| 8 | No private key or password is in a Helm record, argv, environment variable or ConfigMap. | cert-manager keeps CA private keys in Secrets. trust-manager copies only the public certificates into ConfigMaps. | Yes | Decode the newest release record of each chart and search for key material. |
| 9 | Losing one volume loses no org's keys or users. | No | Yes | Delete the system database volume on kind and restore. |
| 10 | No org exhausts the CPU, memory or NATS capacity another org needs. | No | Partial. NATS has no CPU or rate limit. | Read the quota and account JWT. Load one org and measure another. |

### Accepted risks

- Application SQL can call the five write log functions for any operation and key in its project. Each project has a separate database.
- The worker login `wamn_apply` uses `UPDATE (active)` on `identity.org_membership` only to lock rows. The grant also lets it change membership status. The owner accepted the risk on 2026-12-13. The grant adds little because the login can already delete project memberships in an env. `deploy/sql/apply-grants.sql` grants `SELECT (principal_id, org, active)` and `UPDATE (active)` on `identity.org_membership`. It grants `SELECT` and `DELETE` on `identity.project_env_membership`.
- The environment account reads and writes every Secret in its environment namespace. It runs environment apply and `project_env.deactivate`.
- A project account can change another project's release records in the same env's Helm namespace (owner ruling 2026-11-26).
- A project can claim another project's application mount in the same env through its Service's route annotation. It cannot claim another env's host, another org's host or prod (owner ruling 2026-11-27). Future option: a project key in the admission policy.
- Applications on one origin share a browser session. A script fault in one application can act in another application on that origin (owner, confirmed 2026-12-13).
- A host can report a false environment in its heartbeat (T15).
- The runtime operator watches all namespaces. Host pods in tenant namespaces have no finalizer, and the web proxy retries.
- The account that runs Helm keeps list and watch on the non-Secret objects of watched charts.
- One NATS deployment carries scheduler and data traffic.
- The org's control login on the system database keeps a password.
- Shared platform components run across all namespaces and are trusted. Identity is trusted with every key.
- Projects of one environment share one host process. A sandbox escape or host defect in one project's component reaches the database logins of the others. A host group per project is a future option, at one more host pod per project and environment.
- Orgs share nodes by default.
- The control service spans every environment of its org.
- Host and CDC reader NATS creds do not expire. Identity revokes them.
- Host pods read encrypted connection credentials through the project platform login.
- The environment chart includes the stock chart's private template files by path. The chart update review catches a file move.
- Inside one project database, an early guest commit can store partial work before the host detects it (T14).
- The shipped CLI starts the flow without a browser binding. `connection.authorize` is an authenticated route for a project admin. Until the binding exists, someone who holds the authorization URL can authorize their own provider account into the connection that the admin selected. (owner, 2026-12-14, until the browser binding exists)
- During a rollout the old code cannot open new connections on an egress port that the new release dropped. Future option: render the ports of both releases.

### Assumptions about the cluster

| Assumption | How to verify | What fails if false |
| --- | --- | --- |
| The CNI enforces NetworkPolicy. kind uses kindnet. | The [cross-org refusal test](../operations/running-tests.md#kind-smoke-run). | Every network rule. Isolation falls back to authentication. |
| No org user holds a Kubernetes credential. | No RoleBinding or ClusterRoleBinding names a user or group subject. | Goals 1, 2 and 5. |
| The wasmtime sandbox holds. | Keep the pinned version current. | Every boundary inside a host pod. |
| cert-manager, CloudNativePG and the runtime operator are trusted cluster-wide. | Read their ClusterRoles after each chart bump. | Goal 1. The operator reads Secrets in every namespace. |
| Components and images are pinned by digest. | The environment chart refuses a host image with no digest. The operator, identity and web proxy images have no digest requirement (F). | A moved tag changes code with no deploy. |
| The API server checks the audience of a service account token. | A token with another audience is refused by identity and control. | The mapping from namespace to org. |

## 6. Workflow design

Build workflows after the cloud and production work and the inventory app. Do not build workflow versioning, a durable effect log, or new deploy refusals for workflows.

### W1. Two components

- The long-running component keeps only the loops: schedule tick, lease recovery and consumer pull. It is named `trigger`, in `packages/guests/trigger`, and sits in the workload's `service:` field.
- The workflow walk is its own component, started for each run. It is named `workflow`, in `packages/guests/workflow`, matching the WIT package `wamn:workflow`. The host calls it for a Request workflow. `trigger` calls it for queued, scheduled and message-started runs.
- `packages/guests/workflow-service` goes. When the existing ingress stop path goes, remove `normalize_explicit_ingress_stop` and `WorkloadDrain` with it.
- The gain is that a trap in a run's store ends that run only. An ordinary node error or failed run is a handled result and does not stop the loops.
- In text, write "the `trigger` component" when the component is meant, because a workflow also has a trigger.

### W2. One subscribe path

- Every subscriber gets its own durable pull consumer: a workflow, or a handler that a component declares in `wamn.k`. This covers Topic and Data change.
- The host creates consumers. `trigger` pulls them with the stock `open-pull-consumer` and dispatches.
- The consumer names its target, so a topic message cannot be handed over as a data change.
- Two components may listen to the same topic. Each has its own consumer.
- `ingress` keeps HTTP only. Remove the `ingress` NATS entry and the unnamed workload NATS entry.
- Retire the environment's `ingress` NATS user. Stop issuing its credentials during environment apply.

### W3. Consumers of declared handlers

- The host creates a declared handler's consumer at workload start (`services/host/src/host/workflow.rs::on_workload_resolved`). It creates what is missing and deletes nothing.
- Each such consumer carries an inactive threshold of 7 days, the stream's age limit. The NATS server removes a consumer nobody pulls for that long. An application stopped longer than that loses its backlog and starts again at new messages.
- A new consumer starts at new messages after the first deploy that declares it. Later deploys do not move it.
- A Data change handler gets one consumer per component and model, with at most three filter subjects, one per op. A topic handler gets one consumer per component.
- When a handler's consumer cannot be created, the host refuses to start that workload. The rollout then does not become available, and the old release keeps running.
- Workflow consumers are created at enable and deleted at disable.
- Building this changes host code and needs a host image rebuild.
- W12's first item is decided before this is built: how a handler's consumer changes when a release changes its subjects.

### W4. Delivery

- Delivery is at least once. The order of Data change delivery is not guaranteed: during a rollout the old and new release pull the same consumer, which allows 64 unacknowledged messages (`crates/broker/src/events.rs::event_consumer_config`). A handler that needs order compares the event with the current row.
- A deploy has no drain for one workload. Teardown marks the workload released, aborts its service, removes its routes and unbinds its plugins (upstream `engine/workload.rs::release`). Work in the aborted service stops mid-run: a Request workflow fails, a queued run waits for its lease to expire, and a handler delivery is sent again after the ack wait.

### W5. Topics

- Topic messages get a second stream per project and environment, separate from the data change stream, with the same limits as environment data: 256 MiB and 7 days, dropping the oldest message when full.
- The subject is `<topic prefix>.<project>.<application>.<name>`.
- Every application workload gets a named `wasmcloud:nats` entry `topic`, which connects as one NATS user per environment that may publish only on the topic prefix. Each workload's `subject-allow` on that entry is narrowed to its own project and application.
- A publish is the stock `jetstream.publish`. It returns once the stream has stored the message and removes duplicates by `Nats-Msg-Id`. A publish never goes through the project database, and it is not part of the database transaction.
- A new topic needs no deploy.
- The body on the wire and in the stream is bytes, passed on unread. The publisher picks the format.
- Three formulas must count two streams per project: the account's stream count and disk storage (`crates/identity/src/nats/claims.rs::account`), and the NATS store and its volume (`deploy/charts/platform/values.yaml`).
- The edge device must support topics. That work is deferred.

### W6. Topic handlers in application code

- `wamn.k` gets a `topic` block on a component, beside `data_change`: `role`, `subjects` and `host_transaction`, on by default.
- A subject is written `<application>.<name>`, with `*` and `>` allowed. Deploy adds the topic prefix and the project. A component may listen to any application in its own project.
- One consumer per component holds all its subjects. NATS refuses overlapping filter subjects in one consumer, so release planning refuses overlapping subjects inside one component.
- The component exports `wamn:handler/topic`: `handle: async func(subject: string, body: list<u8>) -> result<_, string>`.

### W7. Topic entry and publish in workflows

- The Topic entry holds subjects, typed by the author and stored in the workflow graph, and a body setting `json` or `bytes`. A workflow does not depend on any `wamn.k`.
- Its consumer starts at new messages after enable. Authoring refuses overlapping subjects in one entry.
- The workflow input is `{"subject": ..., "body": ...}`. A `bytes` body arrives as base64 text. The node contract does not change.
- A workflow publishes through the platform node component `topic-publish`, built like `blob-put`. It waits for the stream's ack. Its message id is built from `delivery-id`, `node-id` and `occurrence`. Its subject is under the workflow's own application only.

### W8. Chain depth

- Every run carries its own id, the id of the first run in its chain, and a depth (`crates/event/src/lib.rs::Causation`). A message at depth 16 or more starts no run (`crates/event/src/matching.rs`).
- The depth is carried over topics: `topic-publish` writes the run's depth plus one in a header, and `node-context` carries the depth for every node.
- Application code that publishes with the stock call drops the chain.

### W9. Data change conditions and input

- A condition that reads an [unavailable column](../architecture/platform-services.md#events) counts as passed, and the run is admitted. Today an absent column reads as null and the condition turns false without notice (`crates/event/src/matching.rs::EventContext`).
- Workflow input gains the unavailable column list and the change's source identity: `identity`, `txid`, `commit_ts` and `entity`. `identity` is unique per change. `txid` alone is not.
- This forces a host image rebuild.

### W10. HTTP node retries

- A request that was not sent is retried for any method.
- An unknown outcome is retried only for GET, HEAD, PUT, DELETE and OPTIONS, or when the node has a setting saying that the receiving API honours the idempotency key. The setting's name is not set.
- Otherwise the node ends with an error saying the outcome is unknown.
- Unknown means a timeout, a lost response, another transport error, or a 5xx answer. 408 and 429 count as not applied and stay retryable (I for 408).
- The host already reports not sent, response lost, timeout and other separately (`crates/http/src/lib.rs`). The node treats them all the same today (`packages/guests/http-request/src/lib.rs`).
- Future option: the integration type declares once that its API honours the key.

### W11. Deploys and old workflows

- An unfinished run of a disabled workflow never stops a deploy. Such a run fails with `unresolvable-name` when it reaches a component that is gone.
- Workflows are migrated like any other change. A component that workflows use is removed in two deploys: first it is marked deprecated and stays, then it is removed.
- wamn has no deprecated mark for a component or export today. Its form is part of this design.
- Keep the deploy check of enabled workflows (`crates/env/src/env_sql_effects.rs::check_workflows`).
- A recovered run starts again from the beginning, on the live release.

### W12. Not decided in the workflow design

- What happens to a handler's consumer when a release changes its subjects. Decided before W3 is built.
- An authoring check refusing a workflow whose publish subject matches its own entry subject.
- A run rate limit per workflow.
- A Request workflow gets a new delivery for each caller request, so a caller's own retry has a new key.

### W13. Audit items deferred to Epic 8

- J-07 (`crates/event/src/matching.rs::Conditions::matches`). Data change conditions use JMESPath. The `jsonata` palette guest evaluates JSONata expressions. Keep both, or use JSONata throughout and replace the stored conditions and the old-image check (owner ruling 2026-11-29, defer to the workflow work).
- L-25 (`crates/app/src/app_config.rs::check_authored_workflow`). Workflow authoring uses three hardcoded palette names to exempt calls from the default write classification. In `crates/env/src/app_chart/plan.rs`, set `AppOperation.type_` to `Some(AppOperationType::Read)` for read-only palette exports. Derive this from admitted component effects or declare it in the palette files. Remove the palette branch and the three name exemptions (owner ruling 2026-11-29, defer to the workflow work).
- Q-graph (`packages/guests/workflow-service/src/graph.rs::Graph::parse`). The guest repeats the format 0.3 types and checks. Link `wamn-workflow-graph`, or keep just the fields the guest walks and rely on the host's checks (owner ruling 2026-11-29, defer to the workflow work).
- Q-palette (`crates/env/src/app_chart/plan.rs::published_components`). Deploys omit `blob-put`, `http-page`, `http-request`, `jsonata`, `label-render` and `transform`. Keep them until Epic 8 (owner ruling 2026-11-29, defer to the workflow work). If the guests go, remove their workspace entries, the build code in `crates/build/src/palette.rs`, and the palette publication and bundle output in `xtask/src/platform.rs::run`. If they ship, fix the open guest defects before adding them to the app chart and release. Q-page still needs to cancel a pending send when its deadline passes.
- X-09 (`crates/workflow-graph/src/lib.rs::WorkflowGraph::parse`). The host and guest can disagree on graph validity and repeat the main port name. Share the graph types and checks directly, or split out the portable types and checks first. Share the main port constant too (owner ruling 2026-11-29, defer to the workflow work).
- Q-http (`packages/guests/http-page/src/lib.rs::collect_pages`, `packages/guests/http-request/src/lib.rs::classify_response`). Paging and single requests use separate guests. Merge them with optional paging, or keep two guests and link a shared guest library. Both retry 408. R9-03 (`f7c96cd9a`) moved `classify_status`, `required_string`, `response_error` and `retry_after_ms` to `packages/guests/http-common.rs` (owner ruling 2026-11-29, defer to the workflow work).
- Q-label (`packages/guests/label-render/src/lib.rs::Component::run`). The platform palette includes an app-specific label renderer. Keep all six palette guests until Epic 8. Then remove the label guest, its member entry in `packages/Cargo.toml` and its exemption in `crates/app/src/app_config.rs::check_authored_workflow`. Apps that print labels supply their own renderer (owner ruling 2026-11-29, defer to the workflow work).

## 7. Standing rules

[Repository structure](../structure.md) and [Build and test](../../CLAUDE.md#build-and-test) hold the current rules.

## 8. Tests

### Existing checks to keep

| Boundary | Check | What it shows |
| --- | --- | --- |
| Codec | `cargo test -p wamn-engine --lib operation::json::tests::` | Scalar, correlation, JSON and text, changes, and `outcome` contracts. |
| Effect trace | `cargo test -p wamn-authority --lib effect_span::tests::every_effect_outcome_reaches_the_exported_span -- --exact` | The outcome appears in the exported trace. |
| Composed imports | `cargo test -p wamn-plugin --lib composed_statements_link::an_unnamed_statements_entry_links_every_member_import -- --exact` | The production linker resolves member imports from the artifact. |
| Workflow task state | `cargo test -p wamn-host --test workflow_service_concurrency entry_call_returns_while_cli_run_waits -- --ignored --exact` | A concurrent entry call while `wasi:cli/run` waits returns a refusal instead of trapping. Run `eval "$(cargo xtask prepare-tests)"` first: it builds the guest and sets `WAMN_WORKFLOW_SERVICE_COMPONENT`. |
| Number sequences | `cargo test -p wamn-env --lib env::stage::tests::sequence_defaults_use_map_names_and_refuse_conflicting_declarations -- --exact` | Default resolution and conflicts. |
| Native API | `cargo xtask platform-ui-openapi`; `pnpm --filter @wamn/platform-ui lint`; `pnpm --filter @wamn/platform-ui test` | Generated documents and consumer compatibility. |
| Client transport | `pnpm --filter @wamn/web-runtime test`; `pnpm --filter @wamn/web-runtime lint` | Response classification, request identity, cancellation, credentials and session. |
| Platform egress | `the_platform_handler_checks_egress_addresses` in `services/host/src/host/platform_http.rs` | The address check reaches the ingress. |

Structural selection: `cargo tree --locked -e normal -p <consumer>`, and `cargo xtask test-changes --base <commit>` (it prints commands and runs none).

### Journey tests to rerun when their behaviour changes

Run as `cargo test -p wamn-journey-tests --test <target> <name> -- --ignored --exact`. An exact filter can pass with zero matching tests, so record the executed case names and the skipped and ignored counts.

- `app_routes_kind::a_command_numbers_without_a_record_and_with_a_key_map` and `an_overlay_insert_inherits_numbering_and_actor_stamps`: deployment creates the number sequence rows. Fixture setup must not insert them.
- `write_log::a_claim_commits_with_its_work_or_not_at_all`: the delete response and stored result.
- `host_contracts::a_revoked_grant_is_refused_after_cache_expiry` checks that the host refuses access within the configured cache lifetime after revocation.
- `host_contracts::app_stop_leaves_its_host` and `env_apply_stops_an_unlisted_app_and_keeps_its_data`.
- `nats_outage::the_host_serves_through_a_nats_outage_and_recovers`: run alone, because it stops the shared NATS. During the outage it calls the host pod through a port-forward and logs the web edge status. After NATS returns it waits for the operator, a newer `lastSeen`, the first application's workloads Ready, a call through the web edge, and a second application Ready. The `lastSeen` sample is still taken before NATS stops (F), so a heartbeat in that gap passes that one check. Take the sample just before NATS restarts, and require a strictly newer value after it returns. The later checks already need a reconnected host (I).

### New tests

- On GKE, when a cluster exists: one backup and restore through workload identity (T7), and a check that pods other than the CloudNativePG pods cannot use the backup grant. Cloud resources and their grants are made by the provisioning command, never by a controller in the cluster.
- Two runtime operators in one cluster, when an org first needs its own (T15).

Do not build a fault-injection framework, a crash-point matrix, a WIT-wide property suite, source-text tests, or a schema compared with itself as a wire check.

## 9. Not decided

- The restore cluster's backup grant is open in T7.
- Measure the authority copy period. Control currently uses 60 seconds.
- Measure the NATS limits before changing the provisional defaults.
- Translated field labels remain undesigned.
- Identity's shared request budget: password and machine requests share eight permits per identity replica. Not verified and not measured.
- The two meanings of "operation": a platform action run as a Job, and an application's operation (`wit/wamn-operation`). The account name `<project>-operation` uses the first.
- More efficient message formats for the whole system, covering the data change message, which is always JSON today, and what moves between workflow nodes.

## 10. Sources

- [wasmCloud v2.12.3 source](https://github.com/wasmCloud/wasmCloud/tree/8358f1f56a66c43aedc49f30e2c5d4fa2b4f7ca1): `runtime-operator/internal/controller/runtime/workload_deployment_controller.go`, `deployment_lifecycle_test.go`, `crates/wash-runtime/src/host/http.rs` and `host/mod.rs`.
- [wasmCloud THREAT\_MODEL.md](https://github.com/wasmCloud/wasmCloud/blob/main/THREAT_MODEL.md): hosts are trusted.
- [wasmCloud operator Helm values](https://wasmcloud.com/docs/kubernetes-operator/operator-manual/helm-values/): `allowSharedHosts`.
- The rollback copies the upgrade timeout and wait settings. [Helm 4.3.2 upgrade failure path](https://github.com/helm/helm/blob/v4.3.2/pkg/action/upgrade.go#L580-L590)
- [Helm CRD practices](https://helm.sh/docs/chart_best_practices/custom_resource_definitions/): CRDs in `crds/` are not upgraded.
- [Cargo feature resolution](https://doc.rust-lang.org/cargo/reference/resolver.html#features).
- [OCI Distribution Specification](https://github.com/opencontainers/distribution-spec/blob/main/spec.md#definitions): digests and tags.
- [Kubernetes multi-tenancy](https://kubernetes.io/docs/concepts/security/multi-tenancy/) and [Pod Security Standards](https://kubernetes.io/docs/concepts/security/pod-security-standards/).
- [Kubernetes ValidatingAdmissionPolicy](https://kubernetes.io/docs/reference/access-authn-authz/validating-admission-policy/).
- [kind releases](https://github.com/kubernetes-sigs/kind/releases): v0.33.0 and the v1.36.4 node image.
- [cert-manager supported releases](https://cert-manager.io/docs/releases/), [Helm version support](https://helm.sh/docs/topics/version_skew/), [CloudNativePG 1.30 supported releases](https://cloudnative-pg.io/docs/1.30/supported_releases).
- [GKE Dataplane V2](https://docs.cloud.google.com/kubernetes-engine/docs/concepts/dataplane-v2): chosen only at cluster creation.
- [Workload Identity Federation for GKE](https://docs.cloud.google.com/kubernetes-engine/docs/concepts/workload-identity), [Cloud Storage managed folders](https://docs.cloud.google.com/storage/docs/managed-folders), [Credential Access Boundaries](https://docs.cloud.google.com/iam/docs/downscoping-short-lived-credentials), [Artifact Registry access control](https://docs.cloud.google.com/artifact-registry/docs/access-control), [Service account credentials](https://docs.cloud.google.com/iam/docs/service-account-creds).
- [NATS ADR-34](https://www.github.com/nats-io/nats-architecture-and-design/blob/main/adr/ADR-34.md): filter subjects of one consumer cannot overlap. [NATS Server 2.9](https://nats.io/blog/nats-server-29-release): inactive threshold on durable consumers. [JetStream streams](https://docs.nats.io/nats-concepts/jetstream/streams): `Nats-Msg-Id` and discard policy.
- [trust-manager](https://cert-manager.io/docs/trust/trust-manager/).
- [MDN Sec-Fetch-Site](https://developer.mozilla.org/en-US/docs/Web/HTTP/Reference/Headers/Sec-Fetch-Site) and [MDN Set-Cookie](https://developer.mozilla.org/en-US/docs/Web/HTTP/Reference/Headers/Set-Cookie).
- [RFC 9110, idempotent methods](https://www.rfc-editor.org/rfc/rfc9110#section-9.2.2).
- [Salesforce Apex governor limits](https://developer.salesforce.com/docs/atlas.en-us.apexcode.meta/apexcode/apex_gov_limits.htm): trigger depth 16.
