# wamn review: worktree-restructure

This document is the work list for wamn, from the crate cleanup to the workflow design. It states the target, the current code, and how each change is checked. Epic 1 is done and merged: `main` is at `31703d9bb`. The code facts were read before Epic 1. The cited files and symbols, and the behaviour claims of Epic 2 (R2 to R5, C2), were checked again at `31703d9bb`. Before acting on a fact, check the cited file and symbol again.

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
- No network call runs while a database transaction is open (standing owner rule, 2026-11-26). A mail send, an HTTP request, a Kubernetes API call or a NATS request happens before the transaction begins or after it ends. Existing code that breaks the rule is a T16 bullet. Code that Epic 4 added and that breaks it is fixed inside Epic 4. In Epic 5, each such place is fixed in the bead that rewrites its function (owner ruling 2026-11-26, question 13 in [epic-5-scoping](epic-5-scoping/epic-5-scoping.md#7-questions-for-rulings)). [Data access](../architecture/data-access.md#inputs-queries-and-transactions) states the rule for the code.
- A lane that changes a name, a namespace or a wire field also updates every journey that reads it, and the reviewer checks it (standing owner rule, 2026-11-27). At E5.14, `request_path::another_envs_credential_is_refused` still read the credential Secret from the org namespace after E5.11 moved it to the env namespace. [Part 1](wamn-restructure.md#tests) records the rule.
- Every cloud resource that holds tenant data, or grants on it, belongs to one boundary and is permissioned where cloud IAM grants natively: an Artifact Registry repository per org (T8), a backup bucket per environment (T7). Only the provisioning command, run by the platform operator, holds cloud IAM administration. It creates these resources and their top-level grants. A tenant account manages only inside a resource of its own boundary. Org and environment separation never rest on IAM conditions inside a shared resource.

## Order of work

| Epic | Scope | Depends on | Host image rebuild |
| --- | --- | --- | --- |
| 1 | Crate cleanup: R1, in its own document. Done at `31703d9bb`. | — | Yes: `wamn-plugin`, the host and the CDC reader change. |
| 2 | Deletion and API contracts: R2, R3, R4, R5, C2. | 1 | Yes: R2 and R3 touch host crates (`wamn-routes` and `wamn-package` are host crates). |
| 3 | State and lifecycle: C1, L1, L2, L3, L4, L5, L6, L7, L8, L9. | 2. L2 uses the shared Helm helper of R4. | Yes, for L6, L7, L8 and L9, in one rebuild at the end of the epic. |
| Rename | R6. | 3 merged. Runs before 4. | Yes. |
| 4 | Org boundary on kind: T3, T9, T12, and the kind pin and refusal tests of T13. | 1. Can run beside 2 and 3. | Yes: the host's 503 on a failed signing-key fetch (`wamn-authentication`) and the Job security context (`wamn-kubernetes`). The stock host pod already runs as UID 65532, so no `USER` line is added (owner ruling 2026-11-26). |
| 5 | Environment boundary: T1, T2, T4, T5, T10, and the T16 items on connections, connection events and locking. | 4 | Yes, once, at E5.14 after the owner's go: the host's namespace check and `--environment` argument (`services/host/src/host.rs`), and the host crates that E5.1, E5.11 and E5.13 change. |
| 6 | Public addresses: T11, and client base paths. | 5 | Yes, once, at E6.8 after the owner's go, with `edge-web`, `control`, the browser bundles, and `identity` if E6.7 needs it (owner ruling 2026-11-27). The host links `wamn-routes`, `wamn-kubernetes` and `wamn-registry`, and T11 changes how the workload binds its host (correction 7). |
| Inventory app | The example application: text primary keys in the generator, then the `wamn_inventory` package. Spec: [inv-app](inv-app.md). | 6, and the stamp column keys and `uuidv7()` defaults on main. | No (I): the text-key change is in `crates/codegen` and `apps/crates/guest`, which the host does not link. |
| 7 | Cloud and production: T6, T7, T8, the GKE cluster of T13, and the rest of T16. | A GKE cluster, created only with explicit authorization. | Mostly no (I). |
| Cleanup | Removes what Epics 3 to 5 added that the product does not need. The owner rules each item. Not started. | 5 | Not known until the owner rules the items. |
| 8 and later | Workflow design: W1 to W12. | Every epic above. | Yes. |

- Each item is done when its own check, stated in its section, and its refusal tests pass.
- Org separation (Epic 4) comes before environment separation (Epic 5).
- Epics 4 to 7 are required before any real customer. They are not a precondition for Epics 1 to 3.
- T14 and T15 are accepted risks. No epic builds anything for them.
- Epic 1 adds no abstraction. It deletes traits and moves code to its owner.
- Epic 2 sets no target for crate count, file size or test count, and adds no second installed-state model, schema language or universal serializer.
- Epic 3 adds no pending queue, general reconciler, or resolver that looks in several repositories.
- Nothing in the workflow design is built before Epic 8.
- The inventory app starts as soon as Epic 6 is done (owner ruling 2026-11-27). It is not scoped into issues until then.

The owner ruled the 16 questions of [epic-5-scoping](epic-5-scoping/epic-5-scoping.md#7-questions-for-rulings) on 2026-11-26. The rulings and the 16 corrections of [epic-5-scoping](epic-5-scoping/epic-5-scoping.md#1-corrections-to-the-plan) are written into R6, L8, T1, T2, T4, T5, T10, T16 and sections 5, 7, 8 and 9.

The owner ruled the 10 questions of [epic-6-scoping](epic-6-scoping/epic-6-scoping.md#7-questions-for-rulings) on 2026-11-27. The rulings and the 12 corrections are written into T2, T11 and sections 7 and 8.

Two items outside the workflow design wait for it: the deletion of the unnamed NATS entry (T10), and the removal of the `ingress` NATS entry and user (I).

Every change records: the commit, the owner removed or moved, the interface exercised, the cases that ran, and any claim left untested. A deletion needs a clean build of the affected packages and the relevant existing checks, nothing more.

## 1. Structure and deletion

### R1. Crate roles, planes and owned I/O

R1 is Epic 1, and it is done (commit `31703d9bb`). Its facts, rule, steps and check are in the separate document [wamn Epic 1: crate cleanup](https://claude.ai/artifact/DibKy7Cx6B1SVEeXoUW9Le). The crate rule is in `docs/structure.md`. Code review enforces it, and no lint checks it.

### R2. Delete unused machinery

**F**, by workspace search for callers.

| Delete | Why | Keep |
| --- | --- | --- |
| `Analysis`, `Authorities`, `ReleaseFacts`, `Notice`, `Observation` (`crates/environment/src/environment/analyse.rs`) and `analyse/plan.rs::refusals` | No caller outside the module. | The live readers: `read_row`, `read_project` (`crates/environment/src/environment_sql_effects.rs`), and the installed-state and schema readers. |
| `ConnectionExecutionClosure` and the `closure` field (`crates/connection/src/connection.rs`) | One variant, `Released`. Both production constructors set it. Nothing reads it. |  |
| `EffectEvidence` (`crates/authority/src/effect_span.rs`), the `effects` field (`crates/connection/src/connection.rs`), its `Option` plumbing in the HTTP and blobstore adapters (`crates/plugin/src/bound_http.rs`, `crates/plugin/src/blobstore/host.rs`), and its own tests | Production sets `effects: None` (`crates/plugin/src/operation.rs`, `crates/connection/src/connection.rs`). Only unit tests construct it. | `EffectOutcomeGuard` and the exported outcome trace. |
| The bind counters and `linker_entry_binds`, `scope_registrations` (`crates/plugin/src/lib.rs`) | No caller. The comments describe a removed driver. | Correct the comments. |
| `DerivedEvent`, `derived_msg_id`, `verified_derived_source_event_id`, the `Derived` case of `SourceEvent`, and their tests (`crates/event/src/lib.rs`) | Nothing outside the file uses them. The host admits only the `Cdc` case. Topic publish replaces them (W7). | The `SourceEvent` wrapper, so the wire format does not change. |
| `project_env_namespace` (`crates/registry/src/name.rs`) and its validators | Left from an older namespace layout. Only tests call it (F). | `project_env_namespace_stem`, which `crates/platform-install/src/environment.rs` uses (F). |
| `affinity` and `topologySpreadConstraints` in `environment/templates/host.yaml` and the environment values | The stock host template renders neither. | `nodeSelector` and `tolerations`. |
| The Role rule `configmaps get, list` in `environment/templates/credential-access.yaml` | No host code uses it. | The Secret read. |
| The `DELETE` grant on `wamn_run.runs` to `wamn_platform`, the trigger `runs_terminal_delete_only` and its function `guard_terminal_run_delete`, and their comments (`deploy/sql/run-state.sql`) | Their one user, `prune_run_history`, was deleted in Epic 1. No code deletes from the table. `wamn_app` holds only `SELECT`, so the comment that it keeps `DELETE` is wrong (F). | The other grants on the table, and `guard_run_admission_pins_immutable`. |
| `application_release_name` (`crates/environment/src/environment/analyse.rs` and `environment_names.rs`) and `render` (`crates/environment/src/environment/write.rs`) | No caller. |  |

Leftovers to remove with the code they belong to: the `roles` loop with one legal value in the application chart. `normalize_explicit_ingress_stop` (`services/host/src/host.rs`) and `WorkloadDrain` (`services/host/src/host/commands.rs`) are live code in the host shutdown (F). They stay until the ingress code goes, and W1 deletes them. `release.manifestDigest` is not a leftover: rollback reads it (`crates/environment/src/environment/operation/rollback.rs::application`), and the chart writes it into the `wamn.package-digest` annotation (F).

**Check.** Recheck callers when editing. Compile the affected packages and their dependents. Run `effect_span::tests::every_effect_outcome_reaches_the_exported_span`. Delete tests whose only subject is the deleted code. Do not add tests that search for absent fields or count enum variants.

### R3. API contracts, field names and JS clients

**F.** A fixed native route passes through synthetic package metadata, authored JSON shapes (`crates/routes/src/host_route/control/shapes/`, read by `contract_files.rs`), separate Rust request handling (`services/control/src/control_route.rs`), a custom OpenAPI translation (`crates/codegen/src/host_openapi.rs`), generated clients, and runtime interpretation in the browser. The platform UI rebuilds routes and snake\_case to camelCase maps at run time and intercepts the generated client (`apps/platform_ui/src/host-client.ts`).

- Native Rust request, result and error types own their serialized shapes.
- A small explicit owner holds path, method, authority, operation identity and transport envelope.
- OpenAPI and clients are generated from those owners. Schemars derives the schema in line with Serde. It does not define routing or authorization.
- The platform UI uses the wire field names. The runtime renaming and the interceptor go. The public wire does not change: paths, methods, snake\_case fields, optional and null meaning, request identity, declared refusals and outcome handling stay.
- Application APIs follow the same rules for field names and labels below.

**Field names.**

- One name per field. The database column, the wire, OpenAPI and TypeScript use the same snake\_case name. Filters, sort keys, refusal detail paths and `required` lists use it too. Nothing renames a field at run time.
- The one fixed mapping is WIT, which requires kebab-case. Codegen turns `_` into `-` (`crates/codegen/src/authored_wit.rs`), and `crates/engine/src/operation/json.rs` turns `-` back into `_`. It stays.
- Delete in `web/runtime/src/wire.ts`: `FieldMap`, `NestedFields`, `fromWire`, `toWire`, the renaming step in `reviveOutcome`, and the `FieldMap` parameters of `OperationBinding`, `callOperation` and `callEach`. Delete `fieldMap` and the interceptors in `apps/platform_ui/src/host-client.ts`. `transport.ts::refusedInputMember` uses the wire path as it is. `web/runtime/test/conversion.test.ts` goes with the code it tests. The `refusedInputMember` cases in `web/runtime/test/helpers.test.ts` follow the change.
- Keep the wire types, `ResponseContract`, the outcomes and the transport.
- The header comment of `wire.ts` names `crates/codegen/src/client_ts.rs`, which does not exist (F). Correct it.
- Every JS client is generated by `@hey-api/openapi-ts` from OpenAPI: the platform UI from the native API documents, and an application from its published OpenAPI (`crates/codegen/src/generate/publication.rs::openapi`). wamn has no TypeScript emitter of its own (F), and none is added. `apps/wamn_receiving/web` still imports the output of the deleted emitter (`src/forms.tsx`, `./generated/...`), so it does not build (F). Moving it to generated clients is a later epic. R3's checks compile the platform UI only.
- This forces a host image rebuild: `wamn-routes` and `wamn-package` are host crates. The schema derives stay on the workspace's schemars 0.8, unless the baseline difference shows a change in the emitted contract.

**UI labels.**

- A field name is never display text. A screen shows the field's label.
- An application field's label and description are authored in `wamn.k` (`crates/package/src/manifest.rs::FieldText`). The default label is the field name with its underscores as spaces. A label changes no path, wire name or generated identifier.
- The operation contract carries the label (`crates/package/src/client_fields.rs`, `FieldIr.label`), but the published OpenAPI drops it: `crates/codegen/src/generate/publication.rs::object_schema` writes type, enum, nullability and required only (F). No client reads labels today.
- OpenAPI carries the label as the JSON Schema `title` keyword and the description as `description`. Both are API documentation, so they belong in the API contract, and external callers see them too. The OpenAPI is 3.1 with inline schemas (`crates/codegen/src/openapi.rs`), so the keywords sit on each property (F).
- Generated clients and UIs read labels from OpenAPI only, not from the release manifest.
- The native API's Rust types set the same keywords with `#[schemars(title = "...")]` (I). Where the platform UI shows a field, its hand-typed label (for example in `apps/platform_ui/src/application-users.tsx`) moves to those types.
- Not designed: translated labels. A label is one string.
- `visible` goes. It says whether generated tables and details show a field, and nothing reads it after codegen (F). Delete it from `FieldText` and `ContractFieldDeclaration` in `crates/package/src/manifest.rs`, from `FieldIr` and its reads in `crates/package/src/client_fields.rs`, from `crates/codegen/src/generate/operations.rs`, and its assertion in `crates/codegen/tests/manifest_authoring.rs`.
- Screen hints such as visibility, order, control type and translations are not API contract. They get a home in the generated UI design when one needs them, not as OpenAPI extension keys.

**Check.** Keep the old emitted contract as a baseline and review the semantic difference. Regenerate the clients and compile their UI consumers. Send literal requests through the native HTTP service: one allowed read and write, an echoed `request_id`, a declared refusal, a member refused an admin route, and a project admin held to its project. State the expected wire examples independently of the new types. For labels, publish a package with one field that has an authored label and one that has none, and assert that the published OpenAPI gives each field a `title`: the authored label, and the default label.

The two live client tests (`apps/platform_ui/test/control-client.live.test.ts`, `control-org-client.live.test.ts`) skip unless `WAMN_CONTROL_CLIENT_*` is set, nothing sets it, and they name the deleted `crates/execution-host` (F). Reconnect their assertions to a small test setup that serves the current native code, and report a nonzero count of executed cases. Do not restore `execution-host`.

### R4. One implementation of construction and Helm calls

**F.**

- Helm execution policy is split between `crates/kubernetes/src/helm.rs` (`upgrade`, `recover_pending`) and `crates/kubernetes/src/deployment_components.rs` (the explicit rollback). Upgrade waits until the Job deadline, explicit rollback uses `600s`, and recovery rollback passes no timeout. Common command, context, wait and deadline policy moves to `crates/kubernetes/src/helm.rs`. Rollback target selection stays in `crates/environment/src/environment/operation/rollback.rs`.
- `xtask/src/preflight.rs` copies private production code instead of calling it (F): `org_create_objects` copies the shapes of `crates/platform-install/src/org.rs::create` and `org_install.rs::org_job`; `api_destinations` copies `org_install.rs::api_destinations`; and it copies `platform_install.rs::registry_egress`, `crates/environment/src/environment/ensure.rs::host_values`, `lifecycle.rs::reader_values` and `operation.rs::use_pod_registry`. Preflight calls the production builders instead, made public where needed. `registry_egress` is already public. `host_values` reads the system database and the image, and `reader_values` reads the image, so each splits into its reads and a builder with no I/O, which preflight calls. The preflight checks stay.

**Check.** For a pure extraction, compile the callers and keep the existing chart render checks. If output changes, compare only meaningful rendered fields: namespace, service account, image and arguments, mounts, policy scope and artifact references. A render shows object shape, not admission, scheduling or rollback.

### R5. Architecture documents describe the current code

**F.** `docs/README.md` calls `docs/architecture` the current system. Correct these:

- `docs/architecture/execution.md` describes a warm pool of reusable instances. The application chart sets no `poolSize` on application components and `poolSize: 0` on `ingress`. Upstream keeps no instance warm when the value is unset. `crates/engine/src/engine.rs` states that allocator capacity is not reusable guest state. The "Trusted component reuse" section of `docs/operations/deployment.md` documents `--trusted-warm-component-digest` and `WAMN_TRUSTED_WARM_COMPONENT_DIGESTS`, and no code reads either (F).
- `docs/architecture/platform-services.md` says the system database supplies connection parameters. Connection rows are in the project database, written in the project transaction (`crates/connection/src/project_connections/administration.rs`). The integration catalogue is a separate, public, system table.
- The same document describes one basic-auth Secret per authority class. The project chart uses certificate logins (`deploy/charts/project/templates/cluster.yaml`, `crates/identity-protocol/src/authority_class.rs`).
- `docs/plan/wamn-restructure.md` says in one place that `ProjectDatabase` does not exist, and in another that it is a trait in `crates/connection/src/database.rs`. It is now a private struct in `crates/connection/src/project_connections/mod.rs` (F). Correct both.
- `docs/testing/` names six test paths that no longer exist, among them `crates/identity/tests/pat_live`.
- Trust wording: the environment is the shared execution trust group. The project is the data, ownership and recovery boundary.

**Check.** Trace each corrected claim to its code and check its links. Do not add source-text tests or another layer of architecture documents.

### R6. Names: singular tables and the short forms org, env and app

**F.** 25 of the 57 tables have plural names (F, at `6b4db53e1`): in registry, orgs, projects, environments, environment_projects, environment_applications, environment_integrations, environment_application_connections, event_readers, retired_project_envs; in identity, principals, org_memberships, org_roles, project_roles, project_env_memberships, password_credentials, password_logins, password_tokens, password_attempts, renewal_credentials, session_keys, nats_keys; in catalog, packages, workflows; wamn_run.runs; wamn_history.pruning_watermarks. The project platform schema is singular. org is always short. Environment is mixed: env columns, wamn env apply and EnvName, but registry.environments, environment_* tables and Environment* types. Application is always long: application columns and tables, ApplicationName, routes `/api/<application>`.

**Rule.**

- Every table name is singular, for example registry.env, identity.principal, wamn_run.run. platform."user" stays quoted, because user is a reserved word.
- org, env and app are the standard short forms, everywhere: SQL tables and columns, Rust types and modules, wire fields, routes, CLI flags, chart values and wamn.k keys. R6 changes no other abbreviation. Standard PostgreSQL, JWT, SQLx and NATS terms stay. The wamn-owned abbreviations are a T16 item. Edge SQLite tables and test fixtures are in scope (owner ruling 2026-11-25, question 1 in [r6-scoping](r6-scoping/r6-scoping.md#7-questions-for-rulings)).
- One rename pass, after Epic 3 merges and before Epic 4. It changes the public wire and the generated clients.
- The pass bumps every versioned contract that it changes, and the product refuses the old versions (question 7).
- Fresh install only: the pass edits the bootstrap SQL and adds no migrations (question 9). The kind run at the end of the epic recreates `wamn-local`. `wamn-dev` on GCP is not touched.
- org, env, project, app, role and connection cannot be deleted by standard means. They can only be deactivated (owner ruling 2026-11-25). Each of the seven has the commands activate and deactivate, role included (question 4).
  - Add `active boolean NOT NULL DEFAULT true` to the org, project and role tables. The env table (L7) and the connection table already have it.
  - Org: `org.deactivate` and `org.activate`, for the platform operator. An inactive org refuses new commands and new logins. R6 does not touch running workloads and tears nothing down (question 6).
  - Project: `project.deactivate` sets only the project's `active` flag. It no longer changes the env status of the sibling projects (question 6).
  - App: when env apply finds an app missing from the env file, it sets `active = false` on the app row (now `registry.environment_applications`, `crates/environment/src/registry/configuration.rs`). It no longer deletes the row. Adding the app back sets `active = true`.
  - Project in env (now `registry.environment_projects`, renamed `registry.project_env`, question 2): the delete command sets `active = false` and still tears down the project database (`crates/environment/src/environment/delete.rs::delete`). The row stays.
  - Deactivating a project in env deletes its project env memberships. The row history keeps them (question 8).
  - `registry.project_capacity_available` counts only rows with `active = true`. An inactive project-in-env row holds no database and no project stream (`crates/environment/src/environment/delete.rs`).
  - A project added back to an env gets a new `instance_suffix` (`crates/environment/src/environment_sql_effects.rs::reserve_project`). Its old suffix stays in the row history (L8).
  - Drop `registry.retired_project_envs` with its history table, the trigger `project_envs_retire_instance` and the function `registry.retire_project_env`. Nothing reads the table (F, at `9e05a8246` only the trigger writes it). Remove their grants in `deploy/sql/apply-grants.sql`, their entry in the protected relations list (`deploy/sql/system-schema.sql`), the entry in `test-support/grant-tests/tests/system.rs` and the mention in `docs/architecture/data-access.md`.
  - Role: the drop command (`crates/authentication/src/administration/sql.rs::DROP_ROLE_SQL`) becomes `role.deactivate` and sets `active = false`. The user-role and role-permission rows stay. An inactive role grants nothing: every permission check ignores it, and reads `active` on each call, with no cached answer (question 10). `role.activate` restores the same grants.
  - Connection: one `connection.deactivate` replaces `connection.delete` (`crates/connection/src/project_connections/administration.rs`) and `connection.disable` (question 5). It sets `active = false`. It deletes its `platform.oauth_token` and `platform.oauth_authorization` rows. After commit it removes the connection's credential versions from the one project Secret `wamn-credential-<project-env-key>` (F, `crates/kubernetes/src/kubernetes.rs`, correction 14). The credential rows and `platform.connection_generation` stay. R6 adds no `erased_at` column and does not change the trigger `credential_immutable` (owner ruling 2026-11-25). Activating a connection needs a new credential in a new generation. A call through an inactive connection is refused. Each call reads `active`, with no cached answer (question 10). Check this, record it as F, and fix it if it is not true.
  - Rename the command for removing a project from an env, its request type and its `platform_event_type` code to match what it does (now `environment.delete`, `EnvironmentDeleteRequest`, `environment_delete`). The new names are `project_env.deactivate`, `ProjectEnvDeactivateRequest`, `project_env_deactivate` and the CLI command `wamn env deactivate-project` (question 3). Control routes the operation to the env worker explicitly, because the worker selects env Jobs by the `environment.` prefix today.
- No `ON DELETE CASCADE` where the parent has no delete path through the API. Change each such foreign key to `RESTRICT`. This covers the parents org, project, env, project in env, app, role, connection, identity principal, org membership, event reader, `platform."user"`, number sequence and run.
- Keep the cascade only where the API deletes the parent. Of the 27 cascades in `deploy/sql`, only `identity.renewal_credentials.login_id` to `identity.password_logins` has one: expiry cleanup, `password_login::prune_expired` (F, `deploy/sql/system-schema.sql:450`). Env apply deletes the app connection and integration rows itself, so no cascade serves it (F, `crates/environment/src/registry/configuration.rs:171-247`). [r6-scoping/appendix-e-cascades-installs-images.md](r6-scoping/appendix-e-cascades-installs-images.md) records each cascade as F with its delete path.
- `crates/identity/tests/identity_live.rs` deletes a project to test the cascade. Change it to assert that the delete is refused.
- `connection_event` (Epic 5, T16) holds a required foreign key to the connection, because connections are never deleted.
- At `9cf40e569`, the only API deletes of the parents above are the four this rule changes: app, project in env, role and connection (F, a search for `DELETE FROM` outside tests).
- This forces one host image rebuild, at the kind run at the end of the epic, after the owner's go.

## 2. Consistency fixes

### C1. Open installed packages by their recorded digest

**F** for the paths, **I** for the failure.

- Deploy and reset read `catalog.packages.artifact_digest` and open that digest (`crates/environment/src/package_catalog.rs::installed_package_artifacts`).
- Environment apply reads `package_version` (`analyse.rs`), opens the version tag (`stage.rs::open`, `ensure.rs::installed_manifests`), and builds the CDC publication schemas from that manifest (`lifecycle.rs`, `deploy/charts/project/templates/publication.yaml`).
- Package tags are mutable. A publish under an existing tag runs the migration-prefix check and moves the tag (`crates/release/src/release_package.rs::push_package`). The digest is the identity of a package. The version is a tag.
- Sequence (I): deploy A; publish B under the same version without deploying it; apply the unchanged environment. Environment apply then uses B's schemas while the database records A.

**Rule.** One loader opens installed manifests by recorded digest, shared by deploy and environment apply. Version-tag lookup stays for explicit inspection of a published version. Republishing stays allowed. No new installed-state record. No host image rebuild (I). The recorded digest is the package that migrated the project database (`crates/environment/src/apply_package/package_version.rs::record_package_schema`). Deploy and env apply use it for the CDC publication schemas, and reset to rebuild the schema (F). After a failed rollout of B, B's migrations stay applied, so the record stays B while A serves. Helm records the serving release. An equal digest skips nothing: `ApplyOutcome.changed` is never read (F).

**Check.** One journey test with a test-owned fixture and artifact namespace on the real registry: deploy A; add a migration and model with a second schema and publish B under the same version without deploying; confirm the tag names B and the installed record names A; run `wamn env apply` unchanged; assert that the installed digest, the publication's schemas and the stored CDC schema configuration all still describe A. The test must fail on the old reader and pass on the shared loader. The scripted OCI test server cannot tell a tag from a digest request, so it cannot show this failure. Use the real registry path.

### C2. Keep envelope shaping at its boundary

**F.** `crates/engine/src/operation/json.rs` mixes ordinary recursion with special cases for `encoded-json`, `outcome`, `value`, `page` and `changes`, and the change feed record. A test holds that a text field named `outcome` stays an ordinary field.

- Apply the platform envelope and change feed rules from the operation context. Keep ordinary recursive conversion mechanical.
- No conversion plan registry, manifest flags or universal serializer.

**Check.** Keep the five existing codec tests. Adapt the feed test to call the feed boundary after extraction. If the request path changes, keep the write-log journey's delete response and stored-result assertions. The authored type reader refuses nested WIT variants and results (`crates/codegen/src/authored_wit.rs`), so do not invent such cases.

## 3. Lifecycle changes

### L1. The registry is the one authority for applied environment configuration

**F.**

- `env apply` writes the configuration twice (`crates/environment/src/environment/lifecycle.rs::configure_project`). First Helm applies the project chart, whose ConfigMap `<name>-operations` holds the whole environment file (`deploy/charts/project/templates/operations.yaml`). Last, `save_deployment` writes the registry rows (`crates/environment/src/registry/configuration.rs::write`), after the database, certificate, grant, CDC and stream steps. A failure between them leaves the two at different contents.
- The deploy worker reads the ConfigMap as `/etc/wamn/environment/environment.yaml` (`crates/environment/src/environment/worker.rs::execute`). Control's connection routes read the registry (`crates/connection/src/project_connections/administration.rs::required_connection_version`).
- The registry holds everything a deploy needs except `revocation_seconds` (`environment/document.rs` rebuilds it as `None`; `environment/write/plan.rs` requires it).
- `EnvironmentDocument::read` has no caller.

F. `env apply` saves the applied configuration once per project, at the end of `configure_project` (`lifecycle.rs`, `save_deployment`). `readiness_budget_seconds` and `drain_bound_seconds` are already columns of `registry.environments`, and each project's save writes them again (`registry/configuration.rs::write`). `revocation_seconds` has no column. `env delete` reads the drain bound from the environment row (`delete.rs`, `crates/environment/src/registry/deployment.rs::drain_bound_seconds`). I. After an apply that changes one of these fields and fails partway, the environment row already holds the new value while later projects still run the old one.

**Rule.**

- `readiness_budget_seconds`, `drain_bound_seconds` and `revocation_seconds` live on the environment row (`registry.environments`). `revocation_seconds` gets a column there. Env apply writes the three once, after every project finishes, and no project's save writes them. The host group, the worker and `env delete` read them there. Project rows hold only project facts.
- The worker reads the applied configuration with `EnvironmentDocument::read`.
- The `environment.yaml` copy in the `<name>-operations` ConfigMap and its mount go.
- Database sizing stays operator input, in the file and the project release values.
- "Applied" means: a project's row once that project finishes, and the environment row once every project finishes. A failed apply leaves the environment row at its old values, and `env apply` is run again.
- No host image rebuild (I).

**Check.** Extend an existing env-apply and deploy journey: apply a changed value, run a worker operation, observe the value, and confirm the worker no longer needs the mount. `host_contracts::a_revoked_grant_is_refused_within_the_revocation_lifetime` already changes `revocation_seconds`.

### L2. A failed rollout is rolled back at once

**F.**

- `crates/kubernetes/src/helm.rs::upgrade` does not roll back on failure. `recover_pending` clears only pending releases.
- After a failed rollout the WorkloadDeployment holds the new release while the old replica set keeps serving.
- Three readers treat the new release as serving: the egress NetworkPolicy, built from the new release's ports only (`deploy/charts/application/templates/network-policy.yaml`); `connection.delete`, which takes bindings from the WorkloadDeployment spec (`services/control/src/environment_status.rs::applications`); and `environment.status` with the default rollback target (`operation/rollback.rs::target`).
- Grants are additive only (`crates/environment/src/environment_sql_effects.rs::write_runtime_grants`).
- While a deploy Job runs, the environment lock refuses `connection.delete` (`services/control/src/control_route/integration.rs`).
- wasmCloud v2.12.3 names a replica set from its template alone, so a rollback to the old template makes the serving set current again (upstream `deploymentReplicaSetName`, `TestDeploymentRollbackAdoptsExistingReplicaSet`). F for upstream, I for wamn: wamn's template has no value that changes per Helm revision. Not run.
- The operator deletes every replica set other than current and previous before it checks that the current one is available (upstream `reconcileScale`). A new deploy on top of a failed one therefore stops the serving code. Rolling back at once prevents that state.
- A stock Kubernetes Deployment keeps old pods serving through any number of failed rollouts. This behaviour is the wasmCloud operator's.

**Rule.**

- `helm upgrade` runs with `--rollback-on-failure` in the same apply.
- `recover_pending` also rolls back a `failed` upgrade, for a Job killed before its rollback finished. A failed first install is uninstalled, as a pending install already is (I).
- `connection.delete` refuses while the application's workload is not Ready.
- Helm 4.2.2 gives the rollback the same timeout as the upgrade (`pkg/action/upgrade.go::failRelease`). The upgrade timeout is therefore at most half of the time left before the Job deadline.
- The shared Helm helper of R4 owns this budget.
- If the time left after the SQL and the image checks is below a minimum, the deploy stops before `helm upgrade` starts. The minimum is set after measuring a rollout on kind.
- When the rollback also fails, apply reports the original failure and the rollback failure.
- wamn promises nothing about earlier code on a migrated schema. Schema compatibility is the application developer's decision. Rolling back code does not undo a migration.
- The automatic rollback returns the previous code on the migrated schema. When that code does not work there, the developer migrates the schema forward.
- The developer chooses the rollback target with `wamn rollback --revision`. Without it, rollback picks the newest earlier deploy (`rollback.rs::target`) (F).
- A guide for application developers covers breaking schema changes and how package versions mark them. No such guide exists in `docs/` (F). It is written in Epic 3.
- Deploy and rollback do not report Ready until the new template is live (D15, moved from T16 by the owner, 2026-11-25). Without it, a failed release can look Ready on the old replica set, and no rollback runs. The WorkloadDeployment and WorkloadReplicaSet CRDs of runtime-operator 2.12.3 have no top-level `status.observedGeneration`, so the Helm 4.2.2 watcher can accept the previous release's `Ready=True` (F, `deploy/charts/platform/charts/runtime-operator-2.12.3.tgz`).
- wamn copies no upstream code into wamn, and no upstream naming of replica sets. If the only way to tell that the new template is live needs upstream internals, the work stops and a way is proposed to the owner before any code.
- After an apply ends, the desired release is the serving release, so the policy, the delete check, status and the rollback target need no other change (I).
- No host image rebuild (I).

**Check.** One journey: a healthy release A, then a valid release B that fails after its workload is created. B's migration is one that A works with, chosen by the test. Observe A restored and serving, the failure reported, and A's replica set kept. A later successful release C in the same test shows that nothing was left pending.

### L3. Control copies authority into project databases on a period

**F.**

- A revocation commits in the system database first. Control then copies the user's current authority into each project database, one transaction per environment, and stops at the first failure (`services/control/src/control_route.rs::write_applications`, called by `ProjectAdminRevoke`, `OrgAdminRevoke`, `UserDeactivate` and the grant handlers). The route answers `application_write_incomplete` with the environments that finished.
- Repeating the route works: `crates/identity/src/identity/org.rs::revoke_project_admin` does not fail when nothing is left to delete.
- Control already runs a loop every 60 seconds that connects to each project database of its org (`services/control/src/lib.rs`, `retention::identities`).
- While a project database is down, the host cannot read grants from it either (I).

**Rule.**

- That loop also copies the current system authority into every project database of the org.
- A user row in a project database is never deleted, because created_by and updated_by on other rows name it. When a user loses all access to the project, the row stays with status set to disabled, the user's PATs get revoked_at, and the user's role rows go. A later re-add sets the row active again, with no roles. Today remove_user (`crates/identity/src/identity/application/user.rs`) deletes the row, and the delete fails for a user who holds a PAT, because `platform.pat.user_id` is ON DELETE RESTRICT (F). That foreign key stays.
- No pending table, retry record or status route.
- The route keeps answering `application_write_incomplete` at once.
- While control and a project database are up, a revocation reaches that database within one period, plus `revocation_seconds` for the host cache.
- The period is set after measuring the copy. The copy holds the org membership lock briefly (`crates/environment/src/environment_fill.rs::fill`).
- The copy writes only rows that come from the system database. It never removes a grant of a principal who still has access to the project.
- One unreachable project database does not stop the copy to the others.

**Check.** On real system and project databases: leave one copy behind, change the grant again, run one production pass, and assert that the latest state wins. If the code promises it, check that an unreachable target does not stop the others. A one-pass test does not set a bound for a long outage.

### L4. Two repositories per environment

**F.**

- A deploy builds application component references from `<org_origin>/wamn/components` and integration references from `<platform_origin>/wamn/integrations` (`crates/environment/src/environment/worker.rs::execute`). Control passes `Configuration.registry` as the org origin and `Configuration.platform_registry` as the platform origin (`services/control/src/platform.rs::execute`).
- The deploy package resolver reads packages from `PackageRegistry.artifact_base`, set to `<org_origin>/wamn/packages` from the same `Configuration.registry` (`services/control/src/lib.rs::Configuration::platform`). At deploy, the component path and `artifact_base` are in the same org repository.
- Publication reads one org origin, `WAMN_REGISTRY`, and builds `<org_origin>/wamn/packages` and `<org_origin>/wamn/components` from it (`crates/release/src/release_package.rs::RegistryPackagePublisher::publish`). Publication, the worker and control share one function for the two paths (`crates/registry/src/lib.rs::org_artifact_bases`), so the two bases are always in the same org repository (owner ruling 2026-11-25).
- An integration component's digest comes from the platform catalogue by type and version (`bindings.rs::analyse`, `registry.integration_type_version`). The catalogue has no org column. The version comes from the environment file.
- `ingress` and the workflow service come from the chart's stamped image set (`crates/platform-install/src/release_chart.rs::image_set`).

**Rule.**

- Integrations are public: an integration type and its component are platform code, the same for every org. Connections are private: a connection's row is in the project database and its credential in a Secret of that project environment.
- The org's repository holds what the org publishes. Publish mirrors into it, by digest, every shared artifact that a package pins. The package resolver keeps one base (`PackageRegistry.artifact_base`).
- The platform repository holds integration components and platform components.
- The worker takes the org origin and the platform origin separately.
- In the same change, deploy checks that every resolved image exists before it applies SQL. Today a missing image is found at rollout, after the SQL is in (I).
- Nothing is copied at deploy, at `env apply` or at platform publish.
- The web artifact goes in one of the two repositories. `wamn web push` and `wamn web upload --web` use the caller's `--artifact-base`. The push writes to that base, and the upload reads from it by digest (`services/cli/src/web.rs::run` and `upload`, `crates/release/src/web_artifact.rs::push_web_artifact` and `RegistryWebArtifacts::read_web`). (F)
- No host image rebuild (I).

**Check.** Call `write::release_values` with two distinct repository prefixes and fixed digests. Assert that application and integration references take their owners' prefixes and keep their digests, and that stamped platform references are unchanged. Do not write the expected image references by hand. Cloud pull grants need their own check on GKE.

### L5. wasmCloud v2.12.3

**F.** The pins are in place: wash-runtime v2.12.3 at upstream `8358f1f56`, wasmtime 48.0.10, and runtime-operator chart 2.12.3 in both chart locks and vendored archives. `PlatformHttp` forwards `install_egress_gate` to its ingress (`services/host/src/host/platform_http.rs`), with the unit test `the_platform_handler_checks_egress_addresses`. Connection calls use the stock `EgressAddressPolicy` (`crates/http/src/network_policy.rs`).

Remaining:

- Pin the operator image by digest. The operator image follows the chart's appVersion today, and the restructure plan requires a digest.
- On a cluster that already exists, apply the four changed workload CRDs by hand. Helm does not upgrade CRDs in a chart's `crds/` directory. Fresh kind clusters install them.
- Check two upstream behaviour changes against wamn: a plugin is now bound for a `hostInterfaces` entry that no component imports; and a service that cannot register its ingress again after a restart now spends its restart budget and retries.
- The workarounds X2, X10, X1, X5, C14 and the rollback handling stay. v2.12.3 does not cover them.
- In the Epic 1 kind run at `31703d9bb`, the `runtime-operator` pod restarted 3 times during the platform deploy, because it started before NATS answered, and then became ready (reported by the run, Not verified here). Whether it also happens before Epic 1 is not known. Check it with the operator digest pin.

**Check.** The plan records the v2.12.3 runs as passed on fresh kind clusters: `cargo test --workspace`, the ignored run and every journey test (`docs/plan/wamn-restructure.md`, its v2.12.3 close). Not rerun for this document. The remaining items need the old and new chart render difference and the final operator image reference. The operator image still has no digest (`deploy/charts/platform/values.yaml`, `runtime-operator`) (F).

### L6. Oversized CDC events

F. The CDC reader retries a refused publish without end and does not advance (`crates/event/src/reader.rs::publish_txn`). `max_payload` is 1 MiB. The publication covers whole schemas (`project/templates/publication.yaml`), so one row change over 1 MiB stops capture for its whole project. An unchanged TOAST value is already absent from the event's map (`crates/event/src/lib.rs::Envelope`).

**Rule.**

- The reader leaves out column values until the event fits 1 MiB: the largest first, and values of the old image before any value of the new image. Key and identity columns are never left out.
- The envelope lists its unavailable columns, for both causes: an unchanged TOAST value and a value left out for size. Each entry names the image, `old` or `new`, and the column. An image that is absent stays absent.
- Each trimmed event is logged with its subject, message id, table, omitted columns and size before trimming.
- If the key columns alone do not fit, the reader stops and reports it, as it does for a value that is not UTF-8 (I).
- The reader no longer retries a publish that cannot succeed.
- wamn does not promise the historical value of an unavailable column. A handler that needs it reads the current row.
- The size check is one length comparison on the final bytes, unavailable list included, which the reader already builds (`PreparedMsg`).
- This forces a host image rebuild: the reader ships in the host image (`Dockerfile`, `host` stage).

### L7. Flags are booleans

**Rule.**

- Each of these text flag columns becomes `active boolean NOT NULL DEFAULT true`. In the project database: `platform."user".status`, `platform.environment.status` and `platform.connection.status`. In the system database: `identity.principals.status`, `identity.org_memberships.status`, `registry.environments.status` and `registry.target.status`.
- `identity.principals.disabled_at` goes, with its CHECK. The L8 row history records when a flag changed.
- `'invited'` on `platform."user"` is a separate fact. If any code or SQL sets or reads it, the work stops and reports where. If none does, it goes.
- The schemas are edited in place. No migration.
- Every reader and writer changes, the L3 work included. L3 uses `status = 'disabled'` today. A disabled user becomes `active = false`.
- `wamn_run.runs.status` (the workflow design) and `platform.oauth_token.refresh_status` (Epic 5) do not change.
- This forces a host image rebuild, in the one rebuild at the end of the epic.

### L8. Row history on platform tables

**Rule.**

- Row history uses the existing `wamn_history.create_history_table` and `wamn_history.log_row_change('unlimited')` (`deploy/sql/record-history.sql`).
- In the project database, these tables are logged: `platform.pat`, `platform.connection`, `platform.connection_generation`, `platform.external_system`, `catalog.packages`, `catalog.connection_requirement` and `catalog.workflows`.
- In the system database, these tables are logged: every `registry.*` table, and `identity.principals`, `identity.org_memberships`, `identity.org_roles`, `identity.project_roles`, `identity.project_env_memberships` and `identity.password_credentials`. The record history functions are installed in the system database if they are not there.
- `platform.credential` is logged in Epic 5, after the hint goes (T16). Its history is private: only the platform login reads it, like `pat_history` (owner ruling 2026-11-26).
- These tables are not logged: `platform.oauth_token`, `platform.oauth_authorization`, `identity.session_keys`, `identity.nats_keys`, `identity.password_tokens`, `identity.password_attempts`, `identity.renewal_credentials`, `identity.session_signing_state`, the write log, `number_counter`, the run queue and the run state.
- Grants follow the existing pattern of the logged project tables.
- `registry.environment_application_connections` has no history until R6 gives it a short singular name. `create_history_table` refuses its 67-byte derived constraint name with `history-name-too-long` (F, `deploy/sql/record-history.sql`). The history naming rule does not change (owner ruling 2026-11-25).
- Schema reset empties every catalog table, the catalog history tables included (`crates/environment/src/environment_sql_effects.rs::reset_database`). The reset itself is recorded as a `schema_reset` row in `platform_event` (L9).
- This forces a host image rebuild, in the one rebuild at the end of the epic.

### L9. Platform events

**Rule.**

- `platform_event` is an immutable table in the system database. A trigger refuses every UPDATE and DELETE. No retention job touches it.
- `event_type` and `outcome` are foreign keys to `registry.platform_event_type` and `registry.platform_event_outcome`. Each has `code text PRIMARY KEY` and `label text NOT NULL`. The outcome table also has `success boolean`, NULL for `started`. The schema seeds both tables.
- Event types: `org_create`, `environment_apply`, `environment_delete`, `deploy`, `rollback`, `schema_apply`, `schema_reset` and `capture_gap_repair`.
- Outcomes: `started`, `succeeded`, `failed`, `rolled_back` and `refused`.
- Columns:
  - `id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY`
  - `occurred_at timestamptz NOT NULL DEFAULT clock_timestamp()`
  - `command_id uuid NOT NULL`
  - `event_type` and `outcome`, the foreign keys above
  - `principal_id uuid NOT NULL`, a foreign key to `identity.principals`
  - `org text NOT NULL`, `env text NULL` and `project text NULL`, with no foreign key. Each has a CHECK on the registry identifier pattern (`crates/registry/src/identifiers.rs`).
  - `application text NULL`, with no foreign key
  - `package_digest text NULL`, in `sha256:` form
  - `helm_revision integer NULL`, `job_namespace text NULL` and `job_name text NULL`
  - `failure_summary text NULL`, at most 500 characters, written by wamn on a failed end row only
- Each command writes two rows with the same `command_id`: outcome `started` when it begins, and its result when it ends.
- A command is recorded even when it fails before, or because, its org, environment or project is registered (owner ruling 2026-11-25).
- The provision-org Job records `org_create` as the seeded principal `wamn:provisioning`. The system schema seeds that principal before any org exists, and the provisioning login binds it (F, `deploy/sql/system-schema.sql`).
- Indexes: `(command_id)`, `(org, env, occurred_at)` and `(org, project, occurred_at)`.
- If any code deletes a `registry.environments` or `registry.projects` row, the work stops and reports it. At `67bda3772` only a test deletes one (`crates/identity/tests/identity_live.rs`) (F).
- This forces a host image rebuild, in the one rebuild at the end of the epic.

## 4. Tenancy and security target

The direction is sound and close to stock wasmCloud: loading, scheduling, linking and routing are stock. The org boundary holds at the API and network level. It does not hold at the node level, and nothing in Kubernetes separates environments inside an org. The rules below close that.

Epic 4 is done (`main` at `b66800014`). The current-state statements of T3, T9, T12 and T13 describe the code before Epic 4 (correction 1).

### Findings and their state in code

| # | Severity | Finding | Target | In code |
| --- | --- | --- | --- | --- |
| 1 | High | No pod security on any namespace. The worker can create Deployments and Jobs, so a fault in platform code or tenant input reaching a pod spec could run a privileged pod (I on reach). | T3 | Done for `hosts`, `<org>` and `platform` in Epic 4. Env namespaces get the label in Epic 5 (T1). |
| 2 | High | The host could not read connection Secrets. | The host pod reads them with its own token. | Done: a projected token, read with kube-rs (`crates/kubernetes/src/client.rs::host_credential_secrets`). The Role's ConfigMap rule is deleted by R2. |
| 3 | Low | An unnamed `wasmcloud:nats/jetstream` entry on every workload (`crates/environment/src/application_chart/plan.rs::roles`). Its NATS user cannot publish. | Delete the entry (T10). | Narrowed to the project's stream and subjects. `ingress` needs it for its stock handler export until the workflow design. |
| 4 | High | One org-wide account `wamn-operation-<org>` runs every write Job and can delete the default-deny policy (`org/templates/rbac.yaml`). | T4 | Open. `pods/exec` and `wait_administration` are gone. |
| 5 | High | The system database is one instance with no backup, and holds the NATS operator root and every account key. | T6 | Open. |
| 6 | High | One backup credential for all orgs (`project/templates/cluster.yaml` ObjectStore). | T7 | Open. |
| 7 | Medium | Environments share the org namespace, one quota, one worker. | T1 | Open. |
| 8 | Medium | The quota counts objects and limits `requests.storage` to 500Gi (F, `deploy/charts/org/values.yaml`, correction 2). No LimitRange. Control and the CDC reader set no requests. | T5 | Open. |
| 9 | Medium | In `platform` only identity has an ingress policy. NATS, the system database and the Poolers accept any pod. | T12 | Done in Epic 4. |
| 10 | Medium | The public web proxy lists the ConfigMaps labeled `wamn.route=true` in every namespace before every request, `/healthz` included (`platform/templates/edge-rbac.yaml`, `crates/kubernetes/src/web_release.rs::Releases::routes`, `services/web/src/lib.rs:276`, epic 6 correction 3). | T11 | Closed at d21659a1a (E6.2): web keeps its routes in memory from a Service and a Namespace watch, and its ClusterRole has no ConfigMap right. |
| 11 | Medium | NATS accounts had no limits, and creds never expire. | T10 | Partly done: connections 64, subscriptions 1,024, payload 1 MiB per project times the project count. Consumers unlimited, no revocation, `maxProjects` still used. |
| 12 | Medium | Two CA mechanisms. Helm-made CA keys sit in release records (`genCA` and `lookup` in `identity-certificate.yaml`, `system-database.yaml`). | T9 | Done in Epic 4: cert-manager CAs, trust-manager roots. |
| 13 | Medium | A killed deploy left the release pending. | L2 | Recovery runs under the lifecycle locks. The Helm wait has no margin before the Job deadline. |
| 14 | Medium | A guest `COMMIT; BEGIN; INSERT` can forge `platform.tx_identity` inside its own project database. | Detected, not prevented (T14). | No change needed. |
| 15 | Low | Single-instance project clusters block node drain. | `enablePDB: false` when `instances` is 1. | Open. |
| 16 | Low | Host `affinity` and `topologySpreadConstraints` values are dropped by the stock template. | Delete the keys (R2). | Open. |
| 17 | High if off | NetworkPolicy enforcement is unconfirmed on kind. No GKE cluster exists. | T13 | Enforced on kind, with refusal tests (Epic 4). No GKE cluster exists. |

Sound today (F): orgs never share a namespace and `allowSharedHosts: false` is set; default-deny covers ingress and egress in each org namespace; no wildcard, `escalate`, `bind` or `impersonate` in wamn Roles; database logins use certificates with one CA per project cluster; TokenReview checks audience, service account and namespace; NATS has one inbox prefix per user and no imports or exports; no cross-org path was found through control; each host pod has its own scheduler user limited to its own subjects (`services/identity-service/src/nats.rs::sign_host_user`); the default data user cannot publish; NATS and Postgres images are pinned by digest.

### T1. Namespace layout

- `platform` and `hosts` per installation.
- `<org>` per org: the org's control service and its system database login Secrets.
- `<org>--<env>` per environment (`name::env_key`): the host group, each project's Postgres cluster, CDC reader and certificates, the application workloads, the NATS creds, the quota, the default-deny policy and the pod security label.
- `wamn-helm-<org>--<env>` per environment for Helm release records.
- Control runs once per org, in `<org>`, and is the one actor that spans the org's environments.
- The mapping from a namespace to its org and environment is a row in the system database: a unique `namespace` column on `registry.env` (owner ruling 2026-11-26). Identity and control read it. Neither derives the org from a namespace name.
- Each environment has its own worker login on the system database. A twin of `registry.login_org` reads the environment from the login name, and tables with an environment column check it for worker logins. Control's login stays per org.
- The host reports its pod namespace as its environment through the stock `--environment` argument. Today it reports `settings.org` (`services/host/src/host.rs`).
- Identity checks the environment, not only the org, when a worker asks for NATS creds (`services/identity-service/src/nats.rs`).
- trust-manager copies the CA certificates into each environment namespace, selected by namespace label. The CA values already left the org chart in Epic 4 (F, `crates/platform-install/src/org.rs`, correction 1).
- The route ConfigMaps move into `<org>--<env>`. The web proxy accepts only a route host label `<prefix>--<namespace>` today (F, `crates/routes/src/route_host.rs::valid_route_host`), so the move alone drops every app URL (correction 8). Provisioning sets an org label on each namespace, and the web proxy reads it through a Namespace list and watch. App URLs do not change (owner ruling 2026-11-26). Public addresses stay in T11 (Epic 6).
- Each environment namespace gets its own dev OAuth key `wamn-oauth` when OAuth uses local encryption, so dev and prod share no key (owner ruling 2026-11-26). Today the host and control mount `wamn-oauth` from `<org>` (F).
- Env deactivation keeps the namespace, the NATS account and the streams. Identity refuses new credentials for an inactive env (owner ruling 2026-11-26).
- A new environment changes no platform value and restarts no platform pod.
- With `hostNamespaces: []` and `-host-namespaces=` (`deploy/charts/platform/values.yaml`), the stock operator sends no stop to a deleted host pod in a tenant namespace (F). The plan records, measured on kind, that every `wamn env delete` then waits about 300 s while the host drains, and that the host exits 1 (X5, Not verified here). Its fix is separate design work. It must not list environment namespaces in a platform value, because a new environment changes no platform value (I).

### T2. Environment provisioning

- The platform operator runs one command with the admin kubeconfig, `wamn env create <org>/<env>`, to create an environment (owner ruling 2026-11-26). It creates the namespace with its labels, the org label included, the Helm storage namespace, the quota and LimitRange, the environment account and its Role, the default-deny policy, the mapping row and the worker login Secret. It commits its SQL first, then creates the Kubernetes objects, as `wamn org create` does (`crates/platform-install/src/org.rs`).
- The command is idempotent: a retry finishes a partial run. It checks that the org and env names fit the namespace and database name limits.
- In Epic 5 the command runs on kind only. The registry read grants and the environment's backup bucket, with admin on it for the environment account, are cloud IAM work and stay in Epic 7 (owner ruling 2026-11-26, correction 11).
- Each environment namespace gets one read grant on each L4 repository, the org repository and the platform repository, for all its service accounts. It covers the host, the environment account and every project account. These are cloud IAM grants, and the provisioning command makes them in Epic 7 (moved from L4 by the owner, 2026-11-25).
- `env apply` refuses an env that the operator did not provision. Today it creates the `registry.env` row when the row is absent (F, `crates/env/src/registry/deployment.rs`, correction 7). The CLI calls the org's control service, which starts a Job in the environment namespace as the environment account.
- No wamn component in the cluster gets a cluster-wide right to create namespaces. The cluster-wide rights are token review for control and identity, and the web proxy's Namespace list and watch and its ConfigMap read (F, `deploy/charts/platform/templates/edge-rbac.yaml:16`, epic 6 correction 8). T11 replaces the ConfigMap read with a Service list and watch.
- `wamn env create <org>/<env> --prod` marks the prod env, fixed at first provisioning (T11, owner ruling 2026-11-27).
- An org owner cannot create an environment alone.

### T3. Pod security

- Every tenant namespace, `<org>` and `<org>--<env>`, and `platform` and `hosts`, enforce the `restricted` level, with `warn` at the same level so a preflight dry run shows violations.
- Nodes are shared by default. A node pool is a per-org setting, built when an org first needs it (owner ruling 2026-11-26).
- The host group and the runtime operator pass with the stock chart's hardened defaults. The stock host pod runs as UID 65532 with `runAsNonRoot` (`runtime-operator/values.yaml:399`) (F).
- Pod specs set `runAsUser`. No `USER` line is added to the `Dockerfile` (owner ruling 2026-11-26).
- Needs one security context block (non-root user, `fsGroup`, seccomp, no privilege escalation, all capabilities dropped): control, the CDC reader, the Job manifest in `services/control/src/control_route/operations.rs::manifest`, identity, the web proxy, the platform Jobs, NATS and its init container, and the OpenTelemetry collector. wamn runs a separate NATS chart and sets no security context for it (F).
- Control moves off port 80 to a port above 1024 (I).
- Before enforcing on `platform`, check the whole rendered platform chart.
- Not confirmed: that every CloudNativePG pod passes, including init pods and the backup sidecar. The kind run shows it for the instance, init, join and Pooler pods, with a two-instance project. Backups stay off on kind (T7), so the backup sidecar is confirmed on GKE in Epic 7 (owner ruling 2026-11-26).
- The wamn infrastructure chart creates the `cert-manager` namespace (`deploy/charts/infrastructure/templates/namespaces.yaml`) (F). It is not covered.
- The CloudNativePG controller and its webhook run in `platform` (`deploy/charts/infrastructure/values.yaml`) (F). It stays there under `restricted`, and its rendered pod already passes (owner ruling 2026-11-26).
- The journey capture `hostPath` export in `platform` goes. Journeys collect pod logs instead (owner ruling 2026-11-26).

### T4. Job accounts and the admission policy

- The org-wide account `wamn-operation-<org>` goes. Job accounts and their Roles live in `<org>--<env>`.
- Environment apply and delete run as one environment account per environment namespace, with today's rights and no `pods/exec`.
- Deploy, rollback, stop, schema apply, schema reset and capture-gap run as the project's own account, `<project>-operation`. It names its login Secrets and workloads and holds no Role, RoleBinding or Deployment rights.
- Today deploy, schema apply, schema reset and capture-gap recover and close upgrade the project chart, which renders Roles, RoleBindings and the CDC Deployment. Schema reset also upgrades the shared host release. Deploy and rollback read their own Job (F, `crates/env/src/env/operation.rs`, `crates/env/src/env/capture_gap.rs`, correction 6). Control runs the project chart and host upgrades as an env-account phase of the same operation (owner ruling 2026-11-26).
- `platform.schema` runs as the org worker today, for a list of projects in one env (F, `crates/env/src/env/worker.rs`). It runs as the env account (decided under rule 1, because it is an env-level task). `schema.diff` already runs as `<coordinate>-operation` (F).
- Control decides who may deploy which project (`control_route.rs::admits`). The accounts limit what a faulty Job can reach.
- Every project account can list the Helm records of its environment. They hold chart values, not keys (I). Project accounts write their release records in the env's Helm namespace (owner ruling 2026-11-26). A project account can therefore change another project's release records in the same env. This is an accepted risk (section 5).
- One ValidatingAdmissionPolicy and one binding, installed once by the platform chart, cover what RBAC cannot limit for accounts named `<project>-operation`:
  - no `secretFrom` and no `configFrom` in a WorkloadDeployment;
  - the egress NetworkPolicy has the chart's exact shape;
  - the Service is `ClusterIP`, with no selector and no external address;
  - a workload refers only to the Service with its own name, `<release>-http`.
- The policy needs no data and has no parameter. The binding selects namespaces by an environment label. It covers create and update of WorkloadDeployment, Service and NetworkPolicy. Delete stays with RBAC.
- A platform value selects Deny. Kind defaults to Warn. The kind refusal case sets Deny and makes a server-side dry run as the project account (owner ruling 2026-11-26). Deny is set before any real customer. In Deny mode, a request the policy cannot evaluate is refused. Its CEL expressions use `has()` guards, so a schema change in the upstream wasmCloud resource type makes a check miss rather than fail. Such changes come only with chart upgrades, which go through review and a kind run with the admission refusal test. The account filter is simple text matching that cannot fail.
- Projects of one environment trust each other at run time. The policy does not check the project in workload config, the stream and subject grants, route hosts or object names. A defect in a deploy Job could therefore bind a workload to another project of the same environment.
- Future option: make the plain key `wamn.project` the one source the host reads (`crates/plugin/src/lib.rs::PROJECT_CONFIG_KEY`), drop org, project and environment from the JSON in `wamn.application` (`crates/application/src/application_config.rs`), and add the project check with data. The host reads both today and never compares them. That forces a host image rebuild.
- The policy text is not written.

### T5. Quotas

- A compute quota on every environment namespace: `requests.cpu`, `requests.memory`, `limits.memory`, a LimitRange, and requests on every wamn pod.
- Quotas are data in the system database, applied by the provisioning command. A change needs no chart upgrade and no restart.
- The values per env namespace are provisional, not measured (owner ruling 2026-11-26): the nine object and storage limits of today's org quota, `requests.cpu` 8, `requests.memory` 16Gi and `limits.memory` 32Gi. The LimitRange defaults are a 100m CPU request, a 256Mi memory request and a 2Gi memory limit.

### T6. System database and key custody

- The system database gets a backup. Production runs more than one instance. During development it runs one.
- The NATS operator root key stays in the system database. The signing-key layer goes: `operator-signing`, `system-signing`, `platform-signing` and `environment-signing` in `identity.nats_keys`. Revocation entries then clear only when the account key is rotated (T10).
- Identity is trusted with every key. The key table is encrypted under a cloud KMS key on GCP, and that key outlives the cluster so a restore works.
- The system database's `max_connections` is set once, with headroom. `_system-database.tpl systemDatabaseMaxConnections` goes. The Pooler totals stay chart values, and a change is a reload.

### T7. Backups and files

- No org may read or delete another org's backups, and dev may not reach prod's.
- Postgres pods reach the bucket through GKE Workload Identity Federation, with no stored key.
- One backup bucket per environment, with uniform bucket-level access. Each database cluster writes under `<cluster>/wal/`. No managed folders. Each project database is its own cluster, so each prefix belongs to one project in one environment. Managed folders can be added later on the same prefixes with no data move.
- The provisioning command (T2) creates the environment's bucket. Org and environment separation rest on the bucket boundary, not on IAM conditions inside a shared bucket. The system database backup uses the same mechanism under `platform`. Whether env apply makes any cloud IAM change depends on the grant scope below.
- Open in the chart (F): `project/templates/cluster.yaml` still renders `accessKeyId` and `secretAccessKey` and the path `s3://<bucket>/wal/<name>`; `crates/environment/src/platform_environment.rs::database_values` copies endpoint, bucket and Secret from the installation settings.
- A restore runs as a new cluster `<name>-restore` in the same environment and reads the source prefix in the same bucket. Its access follows the grant scope below.
- The pods need an egress rule to the metadata server.
- Needs one backup and one restore on GKE. Fallback if the plugin path fails: a cloud service account and key per environment.
- Grant scope (open, Epic 7). The host calls the metadata server at run time for its KMS key (`services/host/src/host.rs`, `wamn_key::open`) (F), so one grant to every service account of the environment namespace would let host pods, which run tenant code, read and write backups. Options: one bucket grant per database cluster account (env apply then makes one binding per project); a separate namespace for the environment's database clusters, with one grant made by the provisioning command; or one shared CloudNativePG service account, if CloudNativePG allows it (Not verified). Decided with the GKE check.
- On kind, backups stay off.

**Files.** Application files go through a blobstore connection, an integration of type `gcs` or `s3` (`crates/connection-type/src/lib.rs::blobstore_v1`) (F).

- The endpoint, bucket, prefix and credential are environment-owned. The author names only an object key. The host keeps every key under the prefix (`crates/blobstore/src/confinement.rs::resolve_key`) (F).
- A connection is private to its project, and each application binds its own connections in the environment file. The host checks the binding before it opens a store (`crates/blobstore/src/files.rs`) (F).
- To keep two projects' files apart, or two applications' files within one project, give each its own connection. Separation rests on cloud IAM only when each connection's credential reaches only its own bucket or prefix. With one shared credential it rests on the host's prefix check.
- The org supplies the bucket and credential. wamn creates none (I). The application developer guide states one connection per separation need, each with its own scoped credential.
- Future option: platform-made file storage by default for every application, with the same pattern as backups.

### T8. Registry and deploy credentials

- One repository per org, and one shared platform repository (L4). Artifact Registry grants access per project or per repository only.
- The caller's machine pushes with a registry token of about 15 minutes, handed out by the org's control service. The deployer holds only a wamn token.
- A registry token cannot be narrowed after it is issued (Credential Access Boundaries exist for Cloud Storage only). So a separate cloud identity per org, with write on that org's repository only, issues it. Control's own identity is not used, because on GCP it also opens the credential encryption key.
- The org's publish identity can read the platform repository, for the mirror of pinned shared artifacts.
- `wamn org create` makes the org's repository and its publish identity. The read grants are made per environment (T2).
- Git-style deploys, when built, use token exchange: CI presents its platform's identity token, identity checks it against trusted issuers per org, and returns a 15-minute wamn token.
- Until then, a deployer uses a PAT with a short expiry and a deploy-only role. Whether a deploy-only role exists is not verified.

### T9. Certificates and the CSRF check

- cert-manager makes the identity CA and the system database CA: a self-signed Issuer, an `isCA` Certificate and a CA Issuer, as the chart already does for the NATS CA. The `genCA` and `lookup` blocks go. No chart generates a key.
- trust-manager distributes the CA certificates. Its source namespace is `platform` (I). It is the pinned stock trust-manager chart in the infrastructure chart. The NATS CA moves with the identity and system database roots, so `identityCa`, `postgresCa` and `natsCa` leave the org values (owner ruling 2026-11-26).
- The CSRF key, its cookie `__Host-wamn-web-csrf`, its header `x-wamn-csrf`, `platform/templates/edge-csrf-secret.yaml`, `web/runtime/src/csrf.ts` and the HMAC code in `services/web/src/browser_session.rs` go.
- The web proxy checks `Sec-Fetch-Site` on every unsafe request with a session cookie: `same-origin` and `none` pass, `same-site` and `cross-site` are refused. Without that header it compares `Origin` with `Host`. A request with neither header is refused (owner ruling 2026-11-26, Part 1 amended). Callers that are not browsers use bearer tokens, not the session cookie, so the refusal does not reach them.
- The browser runtime uses the readable CSRF cookie to detect a session change (`web/runtime/src/transport.ts`) (F). In cookie mode the runtime does not reuse reads (owner ruling 2026-11-26).
- The `ingress` guest reads `x-wamn-csrf` for its cache decision (`apps/guests/ingress/src/lib.rs`) (F). That branch goes.
- These rebuild the web proxy image, the web runtime and the bundles that include it, and the `ingress` guest that `ctl` and `control` embed. The CA move changes `wamn-platform-install`, which the CLI, control and identity link (F). They do not rebuild the host image.

### T10. NATS

- One NATS deployment carries scheduler and data traffic. A split is taken only if scheduling is measurably delayed by data traffic. The stock chart keeps it available through a separate data address.
- Each environment's account limits are data with defaults, changed without a redeploy: connections 64, consumers 2,000, subscriptions 10,000, payload 1 MiB, and two streams and 512 MiB of disk per project. None is measured. Identity re-signs and pushes a change.
- The limits are per env in the system database. Identity checks for edited limits every 30 seconds (`services/identity-service/src/nats.rs`, E5.8). The store is 16 GiB on a 20 Gi volume. A short SQL-only reservation counts each storage limit against the store. Identity publishes an unpublished revision again. A shrink below current use is refused (owner ruling 2026-11-26).
- `global.maxProjects` goes, with `registry.meta.max_projects`, `registry.project_capacity_available`, the check in `crates/env/src/env_sql_effects.rs`, the identity setting (`crates/identity/src/identity/nats_store.rs`), the control argument and the chart arithmetic. The platform value is the NATS store size in bytes, holding two streams per project. Identity refuses a storage limit that would overfill the store.
- Whether NATS 2.12 raises its store size by reload is not verified.
- Identity revokes users through the account's `revocations` field. Deactivating a project in an env revokes that project's NATS users. Identity keeps a table of their public keys only. Env deactivation keeps the account and the streams, and identity refuses new credentials for the env (owner ruling 2026-11-26, correction 9). Today the account is retired when the last project leaves the env (F, `crates/env/src/env/broker.rs::after_delete`).
- An entry stays until every JWT it covers has expired. Host and CDC reader creds never expire, so their entries stay until the account key is rotated or expiring creds land. Entries accrue only when a project is deactivated in an env, so they grow slowly (I). The signing-key layer stays until T6 removes it in Epic 7 (owner ruling 2026-11-26, correction 10).
- The stream-admin and recovery Job users are not stored as Secrets. The Job makes a key in memory and asks identity for a JWT that expires with the Job.
- Host and CDC reader creds do not expire. Expiry with rotation is a future option and needs a host image rebuild, because the data, workflow and CDC connections read the creds file once (`crates/broker/src/nats.rs::credentials_options`). The scheduler connection makes a key in memory and asks identity for a JWT at start (F, `services/host/src/host.rs::connect_scheduler_nats`, correction 3).
- Identity gives a project only its own recovery user. Today `POST /nats/users` checks the org only, and the request body names the env, the purpose and the project (F, `services/identity-service/src/nats.rs::sign_user`, correction 4). So any org worker token can get the recovery user of another project in the same org. Identity checks the env, the account and the project from the mapping after TokenReview (T1).
- The unnamed `wasmcloud:nats/jetstream` workload entry goes when `ingress` stops handling Data change (W4).
- NATS has no CPU or message-rate limit per account. A flood from one org can slow scheduling and other orgs.
- During a NATS outage the host keeps serving requests that need no NATS (`tests/journeys/tests/nats_outage.rs`) (F). The web edge does not: the stock runtime-operator drops the application and places it on the host again about 3 minutes after the outage begins, so the edge outage outlasts the NATS outage (measured on kind and recorded in the plan, Not verified here). The plan's remedy before any real customer is a NATS cluster of 3.

### T11. Web proxy and public addresses

The owner ruled the 10 questions of [epic-6-scoping](epic-6-scoping/epic-6-scoping.md#7-questions-for-rulings) on 2026-11-27. The 12 corrections of [epic-6-scoping](epic-6-scoping/epic-6-scoping.md#1-corrections-to-the-plan) are written into this section, T2, the order of work and section 7.

- The proxy keeps its route table in memory. It follows changes with one watch on Services and one on Namespaces, and reads only names, labels and annotations. Today it lists every ConfigMap labeled `wamn.route=true` in every namespace before each request, `/healthz` included, and reads the release ConfigMap by name for static requests (F, `crates/kubernetes/src/web_release.rs::Releases::routes`, `services/web/src/lib.rs:276`, correction 3).
- Route data moves to annotations on the `<app>-http` Service. Control routing moves to annotations on the control Service `c-<org>-http`, read through the same Service watch (ruling 6). Two producers go: the app chart pair in `deploy/charts/app/templates/web-release.yaml` and the org chart pair in `deploy/charts/org/templates/control-route.yaml` (correction 2). `Releases::read`, the per-request list, the edge ConfigMap right and the project Role app ConfigMap rights go with them.
- The edge ClusterRole keeps Namespace list and watch, and adds Service list and watch (F, `deploy/charts/platform/templates/edge-rbac.yaml:16`, correction 8).
- The Namespace watch supplies the org from `wamn.dev/org-name`, tells control from workload namespaces by `wamn.dev/org-workloads`, and supplies the prod label (F, `crates/platform-install/src/env_install/manifest.rs:64`, correction 4). No Service can supply the prod fact.
- Prod is chosen with `wamn env create <org>/<env> --prod`, fixed at first provisioning. An org can have no prod env. Moving prod is not built (ruling 2). The registry has no prod field today (F, `deploy/sql/system-schema.sql:579`, correction 6). `registry.env` gains it, with one prod row per org at most in SQL. The command sets the prod Namespace label after its SQL commits.
- Prod is `<org>.<domain>`. Every other environment is `<env>.<org>.<domain>`. No public address has two hyphens in a row. Internal names keep the double hyphen.
- An application has one mount, `/<project>/<application>/`, with a trailing slash. Its pages, assets, `config.json` and API are under the mount. Org control and identity stay at the host root (ruling 1, correction 12).
- The public native paths are `/<project>/<application>/api/files`, `/api/flow` and `/api/health`. Web translates them to the current native paths. Org control routes and the OAuth callback stay on the org origin (ruling 7). OpenAPI paths and the generated SDKs do not change (I).
- The upstream Host is the Service's internal host, `<app>-http.<org>--<env>.svc.cluster.local`, in place of `routeHost`. Web translates the public path (ruling 5). Today the workload binds the public host as `routeHost` (F, `deploy/charts/app/templates/workloads.yaml:36`), and the host registers its file and flow routes under it (F, `services/host/src/host/platform_http.rs::bind`, correction 7).
- The proxy checks the environment from the name: a route in `<org>--<env>` serves only `<env>.<org>.<domain>`, and only the env marked prod serves `<org>.<domain>`. The two-hyphen rule covers org, env and project slugs, so `<org>--<env>` splits cleanly (F, correction 5).
- An application name is one URL-safe slug segment, with the project slug rule, in Rust and SQL (ruling 3). Today `AppName` accepts any nonempty text without a NUL byte (F, `crates/registry/src/env_app.rs:36`, correction 5). Fixture and example apps that the rule refuses are renamed.
- A project may not take these first segments: `api`, `password`, `oauth`, `assets`, `clients`, `platform-ui`, `healthz`, `invite`, `recover` and `reset`, beside `wamn` and `wamn-*` (ruling 4). `project_id_is_reserved` and its SQL check refuse them (`crates/registry/src/identifiers.rs:84`).
- The label setting goes: `registry.env_app.label`, its check, `UNIQUE (org, label)`, `crates/registry/src/name.rs::app_host`, `crates/registry/src/identifiers.rs::MAX_APP_LABEL_LEN` and `app_label_reason`, `ValuesInput::route_label` in `crates/env/src/app_chart/plan.rs`, `routeHost`, `webClients`, `webDigests` and the env document `label` (correction 1).
- A rollback to an app Helm revision from before T11 is refused. No compatibility path keeps the ConfigMap routes (decided under rule 1, greenfield).
- The default application is a setting of the user, not of the env. After login at the org address, a user lands on the default application, or chooses when there are several. The chooser lists only applications the user may use. These are in Epic 6, as E6.7 (ruling 8). No user setting exists today (F, `deploy/sql/system-schema.sql:220`, `:286`, correction 11). The rest is designed in [landing](epic-6-scoping/landing.md). Owner rulings 2026-11-27: two nullable columns `default_project` and `default_app` on `identity.org_membership`, with the slug checks and no foreign key. A value that names no app the user can use is ignored. `GET /wamn_control/app/mine` lists the user's eligible apps over every env of the org, and `PUT /wamn_control/app/default` sets the default, which control refuses when it is not in the caller's own list. Platform UI serves the landing page at the host root after sign-in, with an org console link for org administrators. One app opens at once, a default among several opens, several with no default show the chooser, and none shows a message and sign-out. With no prod env, the apex lists the user's apps on the env hosts as links. The active role does not change.
- Certificates on kind: the org Helm release owns one certificate `*.<org>.<domain>` with `<org>.<domain>`, in `hosts`, from one local CA Issuer. `edge.acme` goes (ruling 9). Today one certificate `*.<platformDomain>` and one Secret `wamn-edge-tls` serve every host, and `wamn org create` makes no public certificate or DNS record (F, correction 9). GCP Certificate Manager and its certificate map, beside the org repository, stay in Epic 7.
- Built so far: E6.1 to E6.6 landed at a877bff50 and E6.7 at 7a7535507. Route data is one annotation `wamn.dev/web-release` per Service. Web answers 503 until its first lists load. Of two claims on one mount, the first in Service name, then namespace order, wins. The control Service serves the org apex and every env host of its org, because session cookies are host-only. A mount without its trailing slash gets a 308 redirect. Kind keeps port 80 for the CLI and journeys, and the TLS names come from the org certificate (decided under rule 1).
- E6.7 decisions (7a7535507). An app has a browser route when `registry.env_app.client_web` is set. Both routes use the standard control route envelope, and `app.default` answers the declared `not_found` refusal for a value outside the caller's list. The response has no field that says whether the org has a prod env. So the page treats its host as the apex when an entry's host ends with the page host. On the apex with no entry of its own, the page shows the message and sign-out, and lists the env-host entries as links, also when the org has a prod env where the user has no app.
- E6.8 (2026-11-28, wamn-lb3lo.8). One bundle build at 2e5460f6e made every image, identity included, at version 0.1.144: `wamn-host` 89573448c592, `wamn-edge-web` 059fd8a6404e, `wamn-control` 6480c7b445e5, `wamn-identity` 7b07dd2d097a and `wamn-ctl` 519c6e1da275. The first build attempt stopped at the 30-minute output silence limit of xtask, because root ran a second test run on the same machine (F). The build passed when it ran alone. Each of the 14 journey targets ran on its own fresh wamn-local at 9561b4991, which adds only documents to 2e5460f6e. All 14 passed, with 36 cases: `smoke` 4, `isolation` 4, `poolers` 2, `pooler_renewal` 1, `app_routes_kind` 5, `data_change` 1, `host_contracts` 5, `installed_digest` 1, `lifecycle` 4, `request_path` 3, `waits` 1, `workflows` 1, `write_log` 3 and `nats_outage` 1. `request_path` passed on its one rerun, after a lost connection on kind in its first run (T16).
- Mount claims inside one env (found in E6.3, F, `deploy/charts/platform/templates/project-operation-admission.yaml`). The admission policy does not bind the project in a Service's route annotation to the project account that writes it. So a project can claim another project's mount in the same env. It cannot claim another env's host, another org's host or prod, because web takes the host from the namespace and its labels (F). Owner ruling 2026-11-27: an accepted risk, part of the shared env trust group (section 5). Future option, not built: a project key in the admission policy.
- One origin per org and environment: one login covers every application there, and a script fault in one application can act in the others (I).
- Dev cannot act on prod in the browser: a `__Host-` cookie is not sent to another host, and the T9 check refuses `same-site` requests.

### T12. Network policies

- `platform` gets one default-deny ingress policy, and one allow per service naming its real callers: NATS, the system database, the Poolers, the runtime operator and the trace collector. The allow list comes from the tenant egress rules plus the CloudNativePG operator reaching the system database pods (I). It is not written.
- `hosts` gets one egress policy for the web proxy: host group Services, org control, identity, the API server and DNS only. Control is a real callee: route ConfigMaps point the proxy at its Service (F). This policy is enforced on kind only in Epic 4. GCP adds the web bucket path in Epic 7 (owner ruling 2026-11-26).
- Identity trusts `x-forwarded-for` only from the web proxy (owner ruling 2026-11-26). Today it reads the header from every caller that its ingress policy admits, host pods included (`services/identity-service/src/lib.rs:243`) (F). Identity serves the password routes on a separate port, and a network policy lets only the web proxy reach it. Identity reads `x-forwarded-for` only on that port. On every other port it uses the socket IP and ignores the header, also for the source rate limit. A kind case checks that a host pod cannot reach the password port, and that the header sent to another identity port does not change the recorded or throttled IP. The password routes answer only on the password port. On the general port they answer 404 (`services/identity-service/src/lib.rs::IdentityService::respond`), and a kind case checks that a host pod gets 404 for `POST /password/session` on 8443 (owner ruling 2026-11-26).
- The stock runtime-operator NetworkPolicy allows any source (`runtime-operator/templates/operator/networkpolicy.yaml`) (F). It is turned off with the exposed value `networkPolicy.enabled`.

### T13. Cluster versions and NetworkPolicy enforcement

- Not pinned today (F, at eec9f3bf4): mise.toml has no kind entry, deploy/kind/kind-config.yaml sets no node image, and docs/operations/deployment.md names kind 0.32. Pin kind 0.33.0 with a checksum in mise.toml, set kindest/node:v1.36.4 by digest in deploy/kind/kind-config.yaml, and name kind 0.33 in docs/operations/deployment.md.
- Kubernetes stays on 1.36. Moving to 1.37 needs Helm 4.3, cert-manager 1.22 and CloudNativePG 1.31.
- The kind smoke run gets a refusal test: from a pod in one org, connect to a host and to a Postgres pod in another org. Both must fail. The existing `isolation::envs_in_two_orgs_are_isolated` already does this with positive controls (F). The smoke run selects it, and no second test is written.
- A kind case checks section 5 goal 1: no service account of one org can act in another org's namespaces. It derives the accounts from the cluster (owner ruling 2026-11-26).
- Root reads the kind 0.33.0 checksum and the node image digest from the upstream release pages and cites them in the commit (owner ruling 2026-11-26). Acceptance uses a fresh pinned cluster.
- The next GKE cluster enforces NetworkPolicy from creation. Dataplane V2 can be chosen only at creation. The create command goes into `docs/operations/gcp.md`.

### T14. Transaction identity inside a project database

- A forged transaction identity and an early guest commit are detected, not prevented: the host's finish step fails the call and drops the connection.
- A project's own code can falsify who wrote a row, and can leave part of a call stored when the rest fails.
- Future option, not built: only the host sets the identity, through a definer function with a per-connection secret, and a deferred constraint trigger on `platform.tx_identity` fails any commit the host has not marked finished. Not tested.
- Not traced: what an unfinished idempotency record does on a retry after an early commit.

### T15. Host trust and the operator

- A compromised host can report another org's environment in its heartbeat and be given that org's workloads and traffic. The operator copies a host's environment from the heartbeat and places workloads by it (upstream `host_controller.go`, `workload_controller.go::hostEnvironmentFilter`). Per-pod scheduler users do not stop this. This risk is accepted, like shared nodes.
- An operator per org, using the stock `-watch-namespaces` flag, is a per-org setting beside the node pool. It is built and tested when an org needs it. Whether two operators run cleanly in one cluster is not tested.
- Per-pod scheduler users stay. They stop one host taking over another host's id and commands.

### T16. Before any real customer

From the restructure plan's open items (`docs/plan/wamn-restructure.md`) (F for the plan text). Each is designed in its epic.

- Connection budget (Epic 5, owner ruling 2026-11-26). Today the Pooler per-login pools and the computed `max_connections` (206) limit the org count near 12 per system database (wamn-44p7o). The near-12 count is a measured observation, not a computed ceiling. Identity opens more than the 2 x 8 connections in that sum: direct connections for workload routes, and one dedicated connection per replica for JWKS and health (F, `services/identity-service/src/lib.rs`, `services/identity-service/src/users.rs`, correction 15). Identity could not get a database connection under parallel journey load (measured on kind, Not verified here).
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
  - The budget lands before, or together with, T1's per-environment worker logins, which add logins per org.
- One lock per environment (Epic 5). `ensure_env` takes a transaction lock shared by every environment of the issuer (F, `pg_advisory_xact_lock` in `crates/identity/src/identity/nats_store.rs`), so env applies are serialized across all orgs. The NATS account revision check must stay under the lock. A session advisory lock per issuer, org and env, on one pinned connection, replaces it. The resolver lookup and KMS run outside any transaction. A short transaction compares and stores the revision. The push runs after commit under the same session lock (E5.7).
- The connection credential hint (Epic 5, owner ruling 2026-11-26). crates/connection/src/administration.rs stores the last four characters of the raw credential string as hint (F). For a JSON credential that is "} and two characters of the secret, and a unit test expects it. Five responses return it: write, copy, set_credential, get and list (F, `crates/routes/src/host_route.rs`, correction 13). The hint goes: the column `platform.credential.hint`, the field in every response, the OpenAPI, the org-control client and the CLI output.
- Connection responses (Epic 5). The connection handlers still send to_jsonb(c) plus extra columns (crates/connection/src/project_connections/administration.rs), and wamn_routes::host_wire::ConnectionSummary only describes that JSON (F, at eec9f3bf4). A new column changes the wire with no type change, and the OpenAPI, which allows no other fields, is then wrong. The handlers build ConnectionSummary from the row, so the type owns the shape (E5.1).
- Connection parameter schemas accept undeclared fields (Epic 5). The api_key, oauth2_client_credentials, oauth2_authorization_code and aws_sigv4 parameter schemas in deploy/sql/system-schema.sql set no additionalProperties: false, so the validator (crates/connection/src/administration.rs, validates) accepts extra keys, and every connection summary returns a secret placed in parameters. These four schemas must reject undeclared fields.
- System schema migrations (Epic 7), before any install that must survive an upgrade. The system schema loads only when it is absent, and no system migration exists.
- A fleet rollout command (Epic 7), run after `wamn platform deploy`. It applies every org and environment again, records each environment's bundle digest, and can resume.
- NATS as a cluster of 3 with three-replica streams (Epic 7).
- A PriorityClass for production environments (Epic 7).
- Readiness probes for control, which needs a health route, and for the CDC reader, which needs a check that its replication session is open (Epic 7).
- X4 (Epic 7): write-log expiry has no production caller.
- Web proxy egress on GKE (Epic 7, owner ruling 2026-11-26). The web proxy's egress policy exists only on kind (`deploy/charts/platform/templates/edge-egress-policy.yaml`, `provider == kind`). On GKE the web proxy has no egress limit. Add a GKE egress policy with the GCP addresses.
- CDC session failure classes (Epic 7). `services/cdc-reader/src/replication.rs::classify` searches the error text for "invalidat" before it reads the error type (F). A configuration error that names a column such as `invalidated_at`, for example a value that is not UTF-8, is then treated as a capture gap, not as a fatal error. Match the typed errors first.
- Unread project schema report (Epic 7). `crates/environment/src/environment_sql_effects.rs::read_project` runs `platform_migrations::observe_project` on every project read and stores it in `analyse::ProjectState::schema_report`, which no code reads (F). Delete the field and its query.
- Lost connections on kind (Epic 7, wamn-c1zre, owner ruling 2026-11-25). `application_routes_kind` failed in 4 of 9 runs on the Epic 3 bundle: two 503 answers (host pool checkout timeout) and two 401 answers. A probe in the host pod showed TCP timeouts to the project database on port 5432 while DNS, the Service endpoints, the primary's Ready state and the network policies allowed the connection (F). Every one of 16 probe timeouts fell inside a burst of `"Could not receive message" error="netlink receive: no such file or directory"` from kindnet's network policy engine (kindest/kindnetd:v20260528-9350166c, kind v0.32.0) during its nftables syncs (F). The cause is kind's network (I). The 503 is the correct answer to a lost database connection, so the journey gets no retry. Failures occurred at 2 to 6 and at 6 to 10 orgs, so a full cluster is not needed (F). After R9, every netfilter netlink socket in `/proc/net/netlink` and queue 101 in `/proc/net/netfilter/nfnetlink_queue` showed 0 drops and 0 user drops, on a kindnet pod with 0 restarts (F). The kindnet errors are ENOENT ("no such file or directory"), not ENOBUFS, so larger netlink buffers do not help (F). The likely cause is a verdict sent for a packet that is no longer queued, similar to netfilter bug 1766 (kube-network-policies issue 12, kind issue 3713) (I). The fix is outside wamn: a different network policy engine on kind for journeys (for example Cilium or Calico), or a kernel with a fix. At E6.8, `request_path::another_envs_credential_is_refused` failed once: the `env.configure` Job stopped with "identity HTTPS request failed: HTTP Timeout failure". The Job container ran from 05:46:37 to 05:46:43 UTC, and the identity client timeout is 5 s (F, `crates/identity-client/src/lib.rs`). kindnet logged the only two ENOENT lines of that cluster at 05:46:38 (F). Both identity pods were Ready with 0 restarts and logged no error (F). So a lost connection on kind also shows as a Job timeout to identity, and not only as a 503 or a 401 answer from the host (I). The target passed on its one rerun.
- A failed signing-key fetch answers 401 (Epic 4). `crates/authentication/src/route_authentication.rs::PlatformRouteAuthenticator::authenticate_session` maps every `verify(token)` error to `unauthorized()` with no log line (F, on main since be8564fe6a). A new host fetches the JWKS on its first session request (`crates/authentication/src/access_token.rs::AccessTokenVerifier::verify`), so a lost fetch answers 401 (I, the probable cause of the two 401 answers above). On a host session route, a failure to fetch the key answers 503 `authentication-unavailable` and logs a warning. The refresh limiter also answers 503. The host writes no `authentication_event` row. An invalid token stays 401 (owner ruling 2026-11-26). The fix forces a host image rebuild.
- Authentication events (Epic 4, owner ruling 2026-11-26). `authentication_event` is a table in the system database, and identity writes it. No such table exists today (F). The rows are immutable: a trigger refuses every UPDATE and DELETE. Retention is full, with no pruning. `event_type` and `outcome` are foreign keys to lookup tables (`code text PRIMARY KEY`, `label text NOT NULL`). The outcome table also has `success boolean`. A row stores the IP address and the attempted email, also for an unknown user. The host does not write it. The table loads through the bootstrap SQL only. Its write points, codes, columns, indexes and grants are in [the addendum](epic-4-scoping/authentication-event.md), with the owner rulings of 2026-11-26 on its six questions:
  - Identity writes one row per request, at its final decision. Delivery results are outcomes of that row.
  - A success row is written in the same transaction as the session, credential or password change that it records. A refusal is a bounded best-effort write. Revocation and replay protection never depend on the insert.
  - Identity records only the first global, source or account rate-limit denial per bucket and window.
  - A row records `ip_address`, `ip_source` (`socket` or `forwarded`) and `peer_ip_address`. `attempted_email` is text, with invalid UTF-8 replaced, capped at 512 characters. One `org` column holds the org that the request named, and the outcome says whether it was verified.
  - The two Kubernetes-to-NATS credential exchanges are included.
  - Only platform operators read the table, for now.
  - The replies, the dummy password work and the timing of every route stay as they are.
  - The only exception to the second rule is the two delivery routes, `POST /invitations` and `POST /password/recover` (owner ruling 2026-11-26). The token commits in its own transaction, as before. Identity sends the mail with no transaction open. Then it writes the row (`delivery_accepted` or `delivery_failed`) in its own transaction. If that insert fails, identity consumes the token with the existing cleanup after a failed delivery. A crash between the token commit and the row leaves a token with no row, and the token expires on its own.
- Connection events (Epic 5, owner ruling 2026-11-26). `platform.connection_event` is a project table in `deploy/sql/catalog-schema.sql`. No such table exists today (F).
  - `event_type` and `outcome` are foreign keys to lookup tables (`code text PRIMARY KEY`, `label text NOT NULL`). The outcome table also has `success boolean`. Every row has a required foreign key to the connection.
  - The rows are immutable: a trigger refuses every UPDATE and DELETE. Retention is full.
  - Rows record activate, deactivate, a credential change, OAuth authorize, the OAuth callback, and every token refresh outcome.
  - The refresh status column goes. The refresh back-off reads the latest refresh row. The ruling names `platform.connection.refresh_status`, but the column is `platform.oauth_token.refresh_status` (F, `deploy/sql/catalog-schema.sql`). The summary field `refresh_status` reads the latest refresh row (decided under rule 1, no wire change).
  - Project users who may read connections can read its rows, and so can operators.
  - Per-call outcomes are not rows. They are spans, for the durable trace store in Epic 7.
  - A row never holds a token, a secret or an OAuth `error_description`.
  - A success row commits with its SQL change. A row after a remote call commits in its own short transaction. A refusal is a bounded best-effort write, as in Epic 4.
- The host trace sampler (Epic 7, durable traces). The host samples 10% of traces through the constant `TELEMETRY_VARIABLES` in `crates/environment/src/application_chart/plan.rs` (F), which control writes into each host's chart values, so no values file changes it. The sampler becomes a platform setting.
- Hosts send no traces or logs to the kind collector (Epic 7, durable traces). During runs R6 to R9 of wamn-c1zre, the kind collector received only metrics, and its file exporter wrote nothing (F). Find out why.
- wamn-owned abbreviations (epic not set, owner ruling 2026-11-25). R6 keeps `pat`, `tx_identity`, `auth_type`, `meta`, `ops`, `ref`, `max_`, `cdc` and the `e-` prefix. A later pass decides whether each one becomes a full word.
- The generated exclusion test cannot run (epic not set, found in R6). The example `exclusion_diagnostics` in test-support/infrastructure copies only tracked files, but `wamn_codegen::package_manifest_path` reads the compiled `apps/target/wamn/platform_fixture/wamn.json`, so the example stops with "No such file or directory" (F). R6 changed neither file. Their last change is 95dc02cdf (F). The fixture test `generated_update_exclusion_from_postgres` therefore never runs.
- More dead env SQL (epic not set, found in R6). `crates/env/src/sql.rs` still defines `HTTP_ADMITTER_WORKFLOW_COLUMNS`, `HTTP_ADMITTER_SCHEMAS`, five `EXECUTOR_PLATFORM_*` constants and `ensure_platform_group_role_sql`, and no code uses them (F, after the R6 dead-code deletion).
- History pruning has no scheduled caller (epic not set, owner ruling 2026-11-26). After the dead-code removal (e5d3a16af), only `crates/env/tests/history_retention_live.rs` calls `wamn_env::prune_record_history::prune` (F). Until a caller exists, history retention is unlimited in practice.
- Reserved words as table and column names (epic not set, owner ruling 2026-11-26). The package build refuses SQL reserved words as table and column names. Found in R6: the fixture table `app.order` failed in `feed_live` with a syntax error at "order" (F), and R6.1 renamed it to `app.customer_order`.
- Stale docs (epic not set, found in R6). App READMEs name test targets that do not exist, the sync-bench README is stale, the opening of the cluster tests document is stale, the Actors section of `docs/architecture/data-access.md` is stale, and the comment on `has_project_env_membership` is wrong (lane reports, Not verified here). The project history section of `docs/architecture/data-access.md` names `api_key.key_hash`, not `platform.pat.hash`. `docs/operations/building.md` links to the missing `tests/selection.toml` (lane report, Not verified here). `xtask/README.md` places the `wamn-build` library under `xtask/build`, but it is in `crates/build` (found in Epic 4, lane report, Not verified here).
- `control_sql::check_project_roles` probes an ACL to decide authority (epic not set, lane report, Not verified here). Read the role rows.
- An inactive env gets no status mirror row (epic not set, found in R6). `configure_project` writes no `platform.env` row in an inactive env, so EnvStatusReader finds no row there (lane report, Not verified here).
- The pinned WFE snapshot `web/wfe/examples/platform/snapshot/policy/host_route.rs` still uses `project.inactivate` (F, at 363742ea4).
- The platform UI encodes the env slug `envs` as `%65nvs` in its links (found in R6, lane report, Not verified here).
- Two platform UI tests fail on the base without Epic 4 changes (epic not set, found in Epic 4). Root ran them at 9c5f76d9d and with E4.7, and both fail the same way (F). `apps/platform_ui/test/shell.test.tsx` "uses cookies and keeps no token in browser storage" expects an env audience, but `Session` sends the org audience. `apps/platform_ui/test/projects.test.tsx` "shows every environment and member field" gives the member view an inactive project (lane report for the causes, Not verified here).
- Network calls inside open database transactions (epic not set, owner rule 2026-11-26). All of these existed before Epic 4, and Epic 4 added none (audit at c95163cc8, [transaction audit](epic-4-scoping/transaction-audit.md)). Root checked the first two and the identity rows (F). The rest are F in the audit's read. Epic 5 fixes each one in the bead that rewrites its function (owner ruling 2026-11-26): Identity NATS `ensure_env` (E5.7), Control connections (E5.1), Control OAuth and Outbound OAuth (E5.4), Environment configure (E5.11) and Control status (E5.11):
  - Control first owner: `services/control/src/control_route/users.rs` holds the provisioning transaction and the first-owner lock while it calls identity `POST /users`.
  - Control retention: `services/control/src/retention.rs::prune_identities` patches credential Secrets inside its project transaction.
  - Control status: `control_route.rs` set_status writes env status mirrors and reads their login Secrets inside the system transaction. The EnvStatus counts can overlap a login read with an open count transaction. Fixed in E5.11 (4826c2250): the Secrets are read between transactions, and the generations are checked again before the write.
  - Control connections: `control_route/integration.rs` reads the source login for `connection.copy`, and writes, copies and activates credential Secrets, inside the destination project transaction. Fixed in E5.1 (6d0bdcd6d): copy reads its source first, and the Secret version is staged before a short publish transaction.
  - Control OAuth: `oauth_authorization.rs` wraps the PKCE verifier through KMS inside the authorize transaction. The callback exchange does KMS unwrap, a Secret read, the provider token request and KMS wrap inside one transaction. Fixed in E5.1 (6d0bdcd6d) for authorize and in E5.4 (a12248fec) for the callback: every network call runs between SQL transactions.
  - Outbound OAuth: `crates/connection/src/project_connections/oauth.rs::get_token` holds the project transaction and connection lock across KMS and the provider token request. Fixed in E5.4 (a12248fec): no transaction is open across KMS or the provider request. The lease of E5.15 (0488c2172) replaced the session lock.
  - Environment configure: `crates/env/src/env/lifecycle.rs` holds the system transaction across Helm recovery and the host upgrade (600 s Helm timeout). Fixed in E5.6 (c3eb6fb6c) and E5.11 (4826c2250): Helm runs before the SQL transaction.
  - Host workflow change, enable and disable: `services/host/src/host/workflow/lifecycle.rs` holds the administration transaction across NATS connects and JetStream stream and consumer requests.
  - Identity session keys: `crates/identity/src/identity/session_keys.rs` wraps new keys through KMS inside the startup and rotation transactions, and `session_exchange.rs::finish_session` can unwrap the signing key through KMS inside the login and renewal transactions.
  - Identity NATS: `crates/identity/src/identity/nats.rs` bootstrap and `nats_store.rs::ensure_env` call KMS inside their transactions, and `ensure_env` runs the resolver lookup inside its transaction. The push and the delete run after commit (F, `crates/identity/src/identity/nats_store.rs`, `services/identity-service/src/nats.rs`, correction 12). Fixed in E5.7 (d000d36e5) for `ensure_env` and in E5.8 (f3d1a4ce7) for the NATS bootstrap, which inserts its keys conflict-safe. The session key KMS calls stay open.
  - Host request transactions span guest execution: ingress reads and keyed writes, workflow operation nodes, the data-change handler and dynamic SQL streams keep a project transaction open while a guest can call bound HTTP (which can read a Secret) or the object store (`crates/plugin/src/operation.rs`, `operation_sql`). Fixing this one is a design decision, because it gives up one atomic outcome for SQL and the remote effect.
- Late NATS resolver writes (epic not set, found in Epic 5). `services/identity-service/src/nats.rs::State::resolver_request` can time out before a stock resolver write lands, so a write can still land after identity reports a failure (lane report, Not verified here). Preventing it needs a revision check in the resolver (nats-server v2.12.15 `server/accounts.go`).
- Test-only lifecycle lock API (epic not set, found in Epic 5). `crates/env/src/registry/lifecycle_lock.rs::{acquire_app, acquire_shared}` have only test callers (lane report, Not verified here). Align the API and its docs with the exclusive lock that production uses.
- Journey package in the ordinary sweep (epic not set, found in Epic 5). `xtask/src/test_changes.rs::cluster_only` puts the mixed journey package in the ordinary ignored sweep (lane report, Not verified here). Route it to the authorized kind stage.
- Worker update on org memberships (epic not set, found in Epic 5). `deploy/sql/apply-grants.sql` lets workers update org membership activity to support locking (lane report, Not verified here). Move the lock behind a narrow SQL function.
- Inactive org logins at the Pooler (epic not set, found in Epic 5). `deploy/sql/system-pooler-auth.sql::lookup_login` still accepts the logins of an inactive org (lane report, Not verified here). Disable their database roles on deactivation.
- Journey observer key (epic not set, found in Epic 5). `xtask/src/journey_cluster.rs::create_observer` reads the system database admin key on the developer machine for test setup (lane report, Not verified here). Move it to a platform Job.
- OAuth refresh lease (Epic 5, owner ruling 2026-11-27). Closed by E5.15 (0488c2172). A refresh or a callback claims `platform.oauth_token.refresh_lease_until` in one committed update, calls the provider with no transaction open, no lock held and no database connection checked out, and stores the token only under the live claimed lease. The session advisory lock is gone.
- Control env lock through the transaction Pooler (wamn-qvzyz, owner ruling 2026-11-28). Closed by 30867546b. E5.6 (c3eb6fb6c) moved the `control` Pooler to transaction mode, while control still took a session advisory lock for a connection write and released it in a later statement (F, `services/control/src/control_route/integration.rs::integration_administration_in`). The release could run on another backend, so the lock could stay held. Later connection writes then answered `deployment_in_progress`, and `request_path` failed on it on kind (F, 3 of 3 runs at e9f4e3c82). Control now checks the env lock with `wamn_postgres::ENV_TRANSACTION_LOCK_SQL` inside its authorization transaction. A connection write is refused while a worker operation holds the env lock. Nothing is held after the authorization transaction, so a worker operation that starts during a connection write does not wait for it. Control runs no session-scoped statement on the system database.
- Unused OAuth token cache (epic not set, found in Epic 5). `crates/connection/src/oauth_token.rs::Cache` has no writer (lane report, Not verified here). Remove it and its callers.
- Deactivation stops compute (epic not set, the owner sets it, owner ruling 2026-11-27). Deactivating an env or an org stops compute and keeps data. Hosts, workloads and CDC readers scale to zero, and new Jobs are refused. Namespaces, databases, streams, the NATS account and Secrets stay. Activation scales them back up. Project-in-env deactivation stays as ruled: its database is torn down. Until this lands, a deactivated env or org keeps its pods and their resource requests. The kind journeys use a 10m default CPU request, because the journeys never delete their orgs or envs and the 100m default filled the 8-CPU kind node at E5.14 (F, "0/1 nodes are available: 1 Insufficient cpu").
- Runtime operator start order (epic not set, found in Epic 5). The runtime operator exits when NATS is unreachable at startup ("unable to create runtime operator: transport error: dial tcp 10.96.24.17:4222: i/o timeout") and recovers after a restart (F, 3 restarts at E5.14, the previous container log is in the E5.14 evidence). No upstream change. Either order the install so that NATS is Ready first, or accept the restarts.
- A test tool runs once against a real target before it lands (standing owner rule, 2026-11-27). At E5.14, `cargo xtask pooler-capacity` landed without a run on kind. `show_pools` called `psql -Xtw --csv`, and `-t` drops the CSV header, so every snapshot failed with "missing field `database`" (F, 871d1d96d). [Part 1](wamn-restructure.md#tests) records the rule.
- Guest pins in root checks (epic not set, owner ruling 2026-11-26). The root checks that lanes run do not build guests against their pin files, so a router change can land with a stale pin (E4.7, 33532cfc6). Add the pin check to the root checks.
- The stock runtime-operator Service targets a port named `https` that its Deployment does not declare (`runtime-operator/templates/operator/service.yaml`) (epic not set, found in Epic 4, lane report, Not verified here). No caller uses that Service today.
- Stale test docs (epic not set, found in E6.5, lane report, Not verified here). The NetSuite README "Kind fixture" section names the absent `env_apply_kind` target (`apps/netsuite/README.md:232`). The build guide links to the absent `tests/selection.toml` (`docs/operations/building.md:23`), in place of the `cargo xtask test-changes` instructions.
- Platform UI base red (epic not set, F, red at E5.1, E5.4 and at d9d724dcb). `pnpm --filter @wamn/platform-ui test` fails `projects.test.tsx` "shows every environment and member field and links to the member screen" (no element with the text Alex) and `shell.test.tsx` "uses cookies and keeps no token in browser storage". The root checks did not report them. E6.4 fixes the second.
- Browser drivers and the saved data clear (epic not set, found in E6.4, lane report, Not verified here). Both browser drivers still wait for the retired Audiences table. `apps/platform_ui/src/shell.tsx` `saved().clear` resolves without deleting the saved rows and the outbox. The root-page assertions of `apps/platform_ui/test/browser.mjs` also need to follow the landing flow of E6.7 (lane report).
- A rewritten migration moves the package version (standing owner rule, 2026-11-28). A package whose published migration is rewritten in place moves its version in the same commit. A publish under an existing tag runs the append check, and a new tag has none (F, `crates/release/src/release_package.rs::push_package`, `crates/release/src/release_package/plan.rs::validate_append`). Precedent: 42f318cfe. The stamp-key baselines of 3e2cfa72e moved no version, and `wamn deploy` refused them on kind with "changed migration migrations/0001_initial.sql" (F, wamn-2fdt5).
- X5 is in T1.

## 5. Threat model

In scope: the host, control, identity, the web proxy, the CDC reader, the six charts, and NATS and Postgres as wamn configures them. Out of scope: the edge device, `wamn dev`, and wasmCloud's own sandbox.

### Trust decisions

| Question | Answer |
| --- | --- |
| Is component code hostile to other projects of its environment? | No. Projects of one environment trust each other at run time. Inside a project, a forged identity is detected, not prevented. |
| Are orgs hostile to each other at the node? | Yes. Pod security on every tenant namespace. Nodes shared by default, a node pool per org as a setting. |
| Is a host pod inside the control-plane trust? | No. Publish rights are narrowed. The false heartbeat is accepted by default. An operator per org is a setting. |
| Is identity the one point of trust for every key? | Yes. A backup, more than one instance in production, and a KMS key that outlives the cluster. |
| Is the environment a Kubernetes boundary? | Yes. A namespace per org and environment. |

### Security goals

| # | Goal | Today | After the rules | How to check |
| --- | --- | --- | --- | --- |
| 1 | No service account of org A reads or writes an object of org B. | Yes | Yes | `kubectl auth can-i` for every org account against another org's namespaces, and the NetworkPolicy refusal test. |
| 2 | No pod in a tenant namespace runs privileged or mounts a host path. | No | Yes | A server-side dry run of a privileged pod is refused. |
| 3 | No credential of org A opens a database, stream, backup or package of org B. | Database and stream yes. Backup and registry no. | Yes | Use org A's backup and pull credentials against org B's folder and repository. |
| 4 | Only the runtime operator publishes on `runtime.host.>`. | Yes, except each host's own ready subject. | Same | Publish with one host's creds on another host's subject and expect a permission error. |
| 5 | Nothing that runs for dev reads a prod Secret or prod data of the same org. | Project databases and NATS accounts are separate. But the org apply login reads every env of its org, and the org worker names the NATS account in its request (F, correction 5). Kubernetes no. | Yes. Control still spans the org's environments. | `kubectl auth can-i get secret` as the account a dev deploy runs under. |
| 6 | A component reaches only its own project's database and stream. | Yes | Yes, resting on the deploy code. | A component importing plain jetstream reads another project's stream and is refused. |
| 7 | Every committed row is attributed to the caller the host authenticated. | No | No, inside one project database. | Not checked. |
| 8 | No private key or password is in a Helm record, argv, environment variable or ConfigMap. | Yes, except the Helm-made CA keys. | Yes | Decode the newest release record of each chart and search for key material. |
| 9 | Losing one volume loses no org's keys or users. | No | Yes | Delete the system database volume on kind and restore. |
| 10 | No org exhausts the CPU, memory or NATS capacity another org needs. | No | Partial. NATS has no CPU or rate limit. | Read the quota and account JWT. Load one org and measure another. |

### Accepted risks

- The environment account reads and writes every Secret in its environment namespace. It runs environment apply and delete, `platform.schema`, and the env-account phase of project operations (T4).
- A project account can change another project's release records in the same env's Helm namespace (T4, owner ruling 2026-11-26).
- A project can claim another project's application mount in the same env through its Service's route annotation. It cannot claim another env's host, another org's host or prod (T11, owner ruling 2026-11-27). Future option: a project key in the admission policy.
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
- Host pods hold a Kubernetes service account token, against upstream guidance. It can only `get` the credential Secrets of its environment, and the pod already holds every project's database keys and its NATS creds. Mounting the Secrets as files would leave a new credential unreadable for up to about a minute. If the API server is unreachable, an uncached credential cannot be read (I).
- The environment chart includes the stock chart's private template files by path. The chart update review catches a file move.
- The migration appliers stay while the migration directories are empty. System migrations need them.
- Inside one project database, a forged transaction identity and an early guest commit are detected, not prevented (T14).
- During a rollout the old code cannot open new connections on an egress port that the new release dropped. Future option: render the ports of both releases.

### Assumptions about the cluster

| Assumption | How to verify | What fails if false |
| --- | --- | --- |
| The CNI enforces NetworkPolicy. kind uses kindnet. | The refusal test in T13. | Every network rule. Isolation falls back to authentication. |
| No org user holds a Kubernetes credential. | No RoleBinding or ClusterRoleBinding names a user or group subject. | Goals 1, 2 and 5. |
| The wasmtime sandbox holds. | Keep the pinned version current. | Every boundary inside a host pod. |
| cert-manager, CloudNativePG and the runtime operator are trusted cluster-wide. | Read their ClusterRoles after each chart bump. | Goal 1. The operator reads Secrets in every namespace. |
| Components and images are pinned by digest. | The environment chart refuses a host image with no digest. The operator, identity and web proxy images have no digest requirement (F). | A moved tag changes code with no deploy. |
| The API server checks the audience of a service account token. | A token with another audience is refused by identity and control. | The mapping from namespace to org. |

## 6. Workflow design

Built last. Nothing here is built during orders 1 to 4. Workflows are the least important part of the platform and the feature is not complete. Do not build workflow versioning, a durable effect log or new deploy refusals for workflows.

### W1. Two components

- The long-running component keeps only the loops: schedule tick, lease recovery and consumer pull. It is named `trigger`, in `apps/guests/trigger`, and sits in the workload's `service:` field.
- The workflow walk is its own component, started for each run. It is named `workflow`, in `apps/guests/workflow`, matching the WIT package `wamn:workflow`. The host calls it for a Request workflow. `trigger` calls it for queued, scheduled and message-started runs.
- `apps/guests/workflow-service` goes.
- The gain is that a trap in a run's store ends that run only. An ordinary node error or failed run is a handled result and does not stop the loops.
- In text, write "the `trigger` component" when the component is meant, because a workflow also has a trigger.

### W2. One subscribe path

- Every subscriber gets its own durable pull consumer: a workflow, or a handler that a component declares in `wamn.k`. This covers Topic and Data change.
- The host creates consumers. `trigger` pulls them with the stock `open-pull-consumer` and dispatches.
- The consumer names its target, so a topic message cannot be handed over as a data change.
- Two components may listen to the same topic. Each has its own consumer.
- `ingress` keeps HTTP only. `apps/guests/ingress/src/guest/data_change.rs`, the `ingress` NATS entry and the unnamed workload NATS entry go.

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

- A condition that reads an unavailable column (L6) counts as passed, and the run is admitted. Today an absent column reads as null and the condition turns false without notice (`crates/event/src/matching.rs::event_context`).
- Workflow input gains the unavailable column list and the change's source identity: `identity`, `txid`, `commit_ts` and `entity`. `identity` is unique per change. `txid` alone is not.
- This forces a host image rebuild.

### W10. HTTP node retries

- A request that was not sent is retried for any method.
- An unknown outcome is retried only for GET, HEAD, PUT, DELETE and OPTIONS, or when the node has a setting saying that the receiving API honours the idempotency key. The setting's name is not set.
- Otherwise the node ends with an error saying the outcome is unknown.
- Unknown means a timeout, a lost response, another transport error, or a 5xx answer. 408 and 429 count as not applied and stay retryable (I for 408).
- The host already reports not sent, response lost, timeout and other separately (`crates/http/src/lib.rs`). The node treats them all the same today (`apps/guests/http-request/src/lib.rs`).
- Future option: the integration type declares once that its API honours the key.

### W11. Deploys and old workflows

- An unfinished run of a disabled workflow never stops a deploy. Such a run fails with `unresolvable-name` when it reaches a component that is gone.
- Workflows are migrated like any other change. A component that workflows use is removed in two deploys: first it is marked deprecated and stays, then it is removed.
- wamn has no deprecated mark for a component or export today. Its form is part of this design.
- The deploy check of enabled workflows stays as it is in code (`crates/environment/src/environment_sql_effects.rs::check_workflows`).
- A recovered run starts again from the beginning, on the live release.

### W12. Not decided in the workflow design

- What happens to a handler's consumer when a release changes its subjects. Decided before W3 is built.
- An authoring check refusing a workflow whose publish subject matches its own entry subject.
- A run rate limit per workflow.
- A Request workflow gets a new delivery for each caller request, so a caller's own retry has a new key.

## 7. Edits to `docs/plan/wamn-restructure.md`

Part 1 of the plan must state the rules of this document. These Part 1 statements contradict them and must change:

| Part 1 says | Change to |
| --- | --- |
| The org is a namespace with RBAC, a quota and default-deny | `<org>` holds only control and the org's login Secrets. Quota, default-deny and tenant RBAC move to `<org>--<env>` (T1). |
| Environment: a NATS account and its own host group | Add the namespace `<org>--<env>` with its contents (T1). |
| The project is the trust unit | The environment is the shared execution trust group. The project is the data, ownership and recovery boundary. |
| Jobs that run Helm use the org worker | Environment account and project accounts (T4). |
| Environment account storage is 256 MiB per project; limits scale by project count; the install sizes JetStream from `maxProjects` | Limits per environment as data, store size in bytes (T10). |
| Application hosts use `<label>--<org>.<base>`; labels unique in an org | The public address scheme and path form (T11). Part 1 states it, with the Epic 5 label bridge (F, `docs/plan/wamn-restructure.md:42`, epic 6 correction 10). The bridge sentence went at E6.8. |
| The CSRF cookie and header | The `Sec-Fetch-Site` check (T9). |
| One stock `WorkloadDeployment` with one workflow service component | `trigger` and `workflow` (W1). |
| Data change renders a durable subscription per (model, op) aimed at `ingress` | Pull consumers per subscriber (W2, W3). |
| One value each for the NATS, issuer and registry addresses (Part 2, ruling E6) | Two repositories per environment (L4). |
| The environment document has two owners (open item) | The registry owns it (L1). |
| Open item 3.6: nothing in the install fills the `wamn-control-administration-<org>` map that control reads its project logins from | No code reads the map (F). Delete the item. |
| Open items: pod security on org namespaces; backups with one credential per org; narrow the org worker's Role; a web Role per org namespace; org quotas | T3, T7, T4, T11, T5. |
| Open items: `tx_identity` stamps, tamper-evident or definer function | Detected only (T14). |
| Open item: split scheduler NATS from data NATS before the first customer | One NATS. The split is a future option (T10). |
| The environment values already accept `affinity` | The key goes (R2). |

The rows for T1, T2, T4, T5 and T10 are already in Part 1 (F, correction 16). The Epic 5 rulings of 2026-11-26 change Part 1 again: the one-Job rule, the project Role, the Pooler modes, the provisioning command, the OAuth key, the NATS limits and connection events.

Add as rules: pod security (T3), the admission policy (T4), provisioning by CLI command (T2), the failed rollout rollback (L2), the authority copy (L3), the oversized CDC event (L6), the order of delivery (W4), and the kind pin (T13). Replace "Migrations must work with the previous code" with the L2 rule: schema compatibility is the application developer's decision, and a problem is fixed by migrating forward.

Open items in Part 1 that Epic 1 made stale (F, at `31703d9bb`):

- The four dev-dependency cycles through `wamn-test-infrastructure`: `wamn-provision` is gone, and `wamn-postgres` no longer dev-depends on it. Recount the cycles and restate the item.
- X4: the write-log expiry is now in `crates/environment/src/audit_retention.rs`.
- The crate graph review item: `wamn-registry` and `wamn-package` no longer link sqlx. Delete the item.
- Crate shape: `wamn-postgres` is the kernel, with 7 portable wamn dependencies. Delete the item.
- Org, project and environment written five times in workload config: the path is `crates/environment/src/application_chart/plan.rs::roles`.

## 8. Tests

### Existing checks to keep

| Boundary | Check | What it shows |
| --- | --- | --- |
| Codec | `cargo test -p wamn-engine --lib operation::json::tests::` | Scalar, correlation, JSON and text, feed, and `outcome` contracts. |
| Effect trace | `cargo test -p wamn-authority --lib effect_span::tests::every_effect_outcome_reaches_the_exported_span -- --exact` | Outcome tracing survives R2. |
| Composed imports | `cargo test -p wamn-host --test composed_statements_link an_unnamed_statements_entry_links_every_member_import -- --exact` | The production linker resolves member imports from the artifact. |
| Workflow task state | `cargo test -p wamn-host --test workflow_service_concurrency entry_call_returns_while_cli_run_waits -- --exact` | A concurrent entry call while `wasi:cli/run` waits returns a refusal instead of trapping. Run `eval "$(cargo xtask prepare-tests)"` first: it builds the guest and sets `WAMN_WORKFLOW_SERVICE_COMPONENT`. |
| Number sequences | `cargo test -p wamn-environment --lib environment::stage::tests::sequence_defaults_use_map_names_and_refuse_conflicting_declarations -- --exact` | Default resolution and conflicts. |
| Native API | `cargo xtask platform-ui-openapi`; `pnpm --filter @wamn/platform-ui lint`; `pnpm --filter @wamn/platform-ui test` | Generated documents and consumer compatibility. |
| Client transport | `pnpm --filter @wamn/web-runtime test`; `pnpm --filter @wamn/web-runtime lint` | Response classification, request identity, cancellation, credentials and session. |
| Chart render | `crates/environment/tests/release_chart_render.rs` | Chart object properties. Needs Helm. |
| Platform egress | `the_platform_handler_checks_egress_addresses` in `services/host/src/host/platform_http.rs` | The address check reaches the ingress. |

Structural selection: `cargo tree --locked -e normal -p <consumer>`, and `cargo xtask test-changes --base <commit>` (it prints commands and runs none).

### Journey tests to rerun when their behaviour changes

Run as `cargo test -p wamn-journey-tests --test <target> <name> -- --ignored --exact`. An exact filter can pass with zero matching tests, so record the executed case names and the skipped and ignored counts.

- `app_routes_kind::a_command_numbers_without_a_record_and_with_a_key_map` and `an_overlay_insert_inherits_numbering_and_actor_stamps`: deployment creates the number sequence rows. Fixture setup must not insert them.
- `write_log::a_claim_commits_with_its_work_or_not_at_all`: the delete response and stored result.
- `host_contracts::a_revoked_grant_is_refused_within_the_revocation_lifetime`: the cache lifetime and revocation.
- `host_contracts::app_stop_leaves_its_host` and `env_apply_stops_an_unlisted_app_and_keeps_its_data`.
- `nats_outage::the_host_serves_through_a_nats_outage_and_recovers`: run alone, because it stops the shared NATS. During the outage it calls the host pod through a port-forward and logs the web edge status. After NATS returns it waits for the operator, a newer `lastSeen`, the first application's workloads Ready, a call through the web edge, and a second application Ready. The `lastSeen` sample is still taken before NATS stops (F), so a heartbeat in that gap passes that one check. Take the sample just before NATS restarts, and require a strictly newer value after it returns. The later checks already need a reconnected host (I).

- Epic 6 (T11): every journey that builds an app URL changes in the bead that changes the address: `app_routes_kind`, `data_change`, `host_contracts`, `installed_digest`, `isolation`, `lifecycle`, `nats_outage`, `pooler_renewal`, `poolers`, `request_path`, `smoke`, `waits`, `workflows` and `write_log`. They ran at E6.8, each on its own fresh wamn-local, and all 14 passed (T11, owner ruling 2026-11-27).

### New tests

- C1: the digest journey.
- L1: a changed value reaches a worker operation without the mount.
- L2: the failed rollout journey.
- L3: one copy pass on real databases.
- L4: `write::release_values` with two prefixes.
- R3: literal native HTTP requests, the live client tests on a current test setup, and labels in the published OpenAPI.
- The kind smoke run: the NetworkPolicy refusal test (T13, the existing `isolation::envs_in_two_orgs_are_isolated`), the service account check of goal 1, a server-side dry run of a privileged pod that is refused (goal 2), and the admission refusal test: with Deny set, a server-side dry run as the project account of a workload with a `secretFrom` entry is refused (T4).
- One kind run with `restricted` enforced, to confirm the CloudNativePG pods (T3). It uses a two-instance project, so a replica join runs. The backup sidecar is confirmed on GKE (T7).
- On GKE, when a cluster exists: one backup and restore through workload identity (T7), and a check that pods other than the CloudNativePG pods cannot use the backup grant. Cloud resources and their grants are made by the provisioning command, never by a controller in the cluster.
- Two runtime operators in one cluster, when an org first needs its own (T15).

Do not build a fault-injection framework, a crash-point matrix, a WIT-wide property suite, source-text tests, or a schema compared with itself as a wire check.

## 9. Not decided

- Decided on 2026-11-26: the provisioning command is `wamn env create` (T2), and the Pooler modes follow the connection budget (T16).
- The admission policy text, the `platform` ingress allow list, and the restore cluster's backup grant.
- The copy period of L3.
- Measured values for the NATS limits.
- Identity's shared request budget: password and machine requests share eight permits per identity replica. Not verified and not measured.
- Write-log claims whose outcome is unknown never expire, because the pruning has no caller. Not verified. It is the X4 open item.
- The two meanings of "operation": a platform action run as a Job, and an application's operation (`wit/wamn-operation-0.1`). The account name `<project>-operation` uses the first.
- More efficient message formats for the whole system, covering the data change message, which is always JSON today, and what moves between workflow nodes.

## 10. Sources

- [wasmCloud v2.12.3 source](https://github.com/wasmCloud/wasmCloud/tree/8358f1f56a66c43aedc49f30e2c5d4fa2b4f7ca1): `runtime-operator/internal/controller/runtime/workload_deployment_controller.go`, `deployment_lifecycle_test.go`, `crates/wash-runtime/src/host/http.rs` and `host/mod.rs`.
- [wasmCloud THREAT\_MODEL.md](https://github.com/wasmCloud/wasmCloud/blob/main/THREAT_MODEL.md): hosts are trusted.
- [wasmCloud operator Helm values](https://wasmcloud.com/docs/kubernetes-operator/operator-manual/helm-values/): `allowSharedHosts`.
- [Helm 4.2.2 upgrade failure path](https://github.com/helm/helm/blob/v4.2.2/pkg/action/upgrade.go): the rollback copies the upgrade's timeout and wait settings.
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
