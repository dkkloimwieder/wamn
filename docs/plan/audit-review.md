# Review of branch audit (bb8619ce3) against main (720e63170)

Eleven reviewers, one scope each. Findings are verified by each reviewer (F) or inferred (I). The planner verified the high and the correctness findings noted below.

## Rulings needed before these items (D-1 to D-3)

- D-1 (R5-01, R6-01): authority projection ordering. See the planner message.
- D-2: password hashes kept in identity.password_credential_history.
- D-3 (R6-05): one owner of the platform principal UUIDs.

## Findings

### R2-01 [high, F, EDIT] Project data delete uses the legacy Helm waiter
- Where: `crates/kubernetes/src/helm.rs::mutation_arguments`; `crates/kubernetes/src/helm.rs::Wait::DeleteUntil`; `crates/env/src/env/delete.rs::remove_release (outside scope)`
- What: The branch added Wait::DeleteUntil, which passes --wait=legacy to helm uninstall for env deactivate-project --data. The ruling forbids the legacy Helm waiter. A unit test now asserts the legacy flag, so the ruling breach is locked in.
- Quote `crates/kubernetes/src/helm.rs`: `        Wait::DeleteUntil(_) => args.push(OsStr::new("--wait=legacy")),`
- Quote `crates/kubernetes/src/helm.rs`: `        assert!(arguments.contains(&OsStr::new("--wait=legacy")));`
- Action: Use --wait=watcher for the data uninstall (fold DeleteUntil into WatcherUntil-style deadline handling) and delete the test assertion on --wait=legacy; confirm on kind that the watcher waits for the kept Cluster and ObjectStore deletion.
- Planner: Verified. Fix: use --wait=watcher for the uninstall. If Helm 4 refuses watcher on uninstall, raise a ruling question.

### R4-01 [high, F, RESTRUCTURE] Public items that only tests use
- Where: `crates/build/src/composer.rs::compose`; `crates/build/src/lib.rs::composer`; `crates/release/src/web_artifact/upload.rs::upload_web_to_store`; `crates/release/src/web_artifact/upload.rs::upload_platform_ui_to_store`; `crates/release/src/publish_release.rs::PublishManifestError::error_type`; `crates/release/src/component_admission.rs::ComponentProjectionError::error_type`
- What: The ruling says no public item exists only for tests. `wamn_build::composer` is public only for crates/build/tests/app_composition.rs (the branch moved that test there; the only product caller is crate::components). `upload_web_to_store` and `upload_platform_ui_to_store` are public only for crates/release/tests/web_artifact_upload.rs, and both `error_type()` accessors are read only by unit tests. No runtime impact; it breaks the rule.
- Quote `crates/build/src/lib.rs`: `pub mod composer;`
- Quote `crates/release/src/web_artifact/upload.rs`: `pub async fn upload_web_to_store(`
- Quote `crates/release/src/publish_release.rs`: `    pub const fn error_type(&self) -> PublishManifestErrorType {`
- Action: Make composer and the two *_to_store functions pub(crate) and move app_composition.rs and web_artifact_upload.rs into unit-test modules (wamn-build already has the wasmtime/wamn-engine dev-dependencies). Delete both error_type() accessors and let the tests match on the Display prefix or on the private field.

### R9-01 [high, F, DELETE] NetSuite requests still implemented a second time in workflow graphs
- Where: `apps/netsuite/tests/workflows/record_get.json`; `apps/netsuite/tests/workflows/record_create.json`; `apps/netsuite/tests/workflows/record_update.json`; `apps/netsuite/tests/workflows/restlet_call.json`; `apps/netsuite/tests/workflows/suiteql_query.json`; `apps/netsuite/tests/workflows/netsuite_pull.json`; `apps/netsuite/tests/workflows/netsuite_push.json`; `apps/netsuite/tests/mappings.rs`; `apps/netsuite/component/src/operations.rs`
- What: The ruling makes NetSuite requests custom operations of the netsuite component, and operations.rs now builds every record, RESTlet, SuiteQL, pull and push request. The seven workflow graphs still build the same NetSuite paths with jsonata plus wamn_palette-http-request or http-page, and netsuite_pull.json pages SuiteQL itself instead of calling sync.pull. The README points users to these graphs, so two owners of each NetSuite path exist and drift (for example, the pull SuiteQL text lives in both).
- Quote `apps/netsuite/tests/workflows/record_get.json`: `        "sibling": "wamn_palette-http-request",`
- Quote `apps/netsuite/component/src/operations.rs`: `const RECORD_PATH: &str = "/services/rest/record/v1";`
- Action: Delete record_get, record_create, record_update, restlet_call and suiteql_query graphs and their mapping tests in mappings.rs; make netsuite_pull and netsuite_push call netsuite:sync/pull and sync/push and keep only the consumer and checkpoint mapping tests.
- Planner: Follows from D's rulings (NetSuite requests are custom operations; D does not care about the NetSuite workflow): delete the seven graphs, their mapping tests and the README pointer. Palette guests stay.

### R1-01 [medium, F, DELETE] Upgrade-only grant cleanup kept in grant SQL files
- Where: `deploy/sql/apply-grants.sql`; `deploy/sql/identity-issuer-grants.sql`; `deploy/sql/project-platform-grants.sql::revoke_history_insert`
- What: The three grant files ALTER log_row_change to SECURITY DEFINER and REVOKE INSERT on every *_history table, wamn_history USAGE and row_image EXECUTE from apply, control, issuer and platform. project-platform-grants.sql also keeps wamn_app INSERT on history tables whose log function is not a definer. On a fresh install every one of these is a no-op: record-history.sql and the codegen log functions are created SECURITY DEFINER, create_history_table grants only SELECT, DELETE to wamn_platform and revokes wamn_app writes, and no file grants wamn_history to apply, control or issuer. This is a migration path for old databases, which the greenfield ruling forbids.
- Quote `deploy/sql/apply-grants.sql`: `-- This file also runs when the system schema already exists.`
- Quote `deploy/sql/project-platform-grants.sql`: `-- Keep the app grants while an installed log function runs as the writer.`
- Quote `deploy/sql/identity-issuer-grants.sql`: `REVOKE USAGE ON SCHEMA wamn_history FROM wamn_identity_issuer;`
- Action: Delete the ALTER FUNCTION lines, the revoke_history_insert DO blocks and the wamn_history REVOKE lines from apply-grants.sql, identity-issuer-grants.sql and project-platform-grants.sql. The grant tests that probe history INSERT stay as the guard.
- Planner: Verified. Greenfield: delete the upgrade cleanup (ALTER FUNCTION and revoke loops) in the three grant files and the wamn_app revokes in record-history.sql history setup.

### R1-02 [medium, F, DELETE] login_org still accepts org-level wamn_apply_ logins that nothing creates
- Where: `deploy/sql/system-schema.sql::registry.login_org`; `deploy/sql/system-pooler-auth.sql::wamn_pooler.lookup_login`
- What: The branch rewrote registry.login_org() and kept a second family: a session login 'wamn_apply_' || login_hash('wamn.apply.identity.v0.1', org, database) gets that org as its login_org. No Rust, test or SQL code produces such a login (only wamn_apply_env_ worker logins and wamn_control_ logins exist). Any role created with that name would gain org-wide registry authority through a path nothing exercises.
- Quote `deploy/sql/system-schema.sql`: `                'wamn.apply.identity.v0.1', 'org', o.id, 'database', current_database()::text))`
- Quote `deploy/sql/system-pooler-auth.sql`: `           CASE $2 WHEN 'wamn_apply' THEN '^wamn_apply_(env_)?[0-9a-f]{40}$'`
- Action: Remove the wamn_apply_ OR-branch from registry.login_org() and tighten the Pooler regex to '^wamn_apply_env_[0-9a-f]{40}$'.

### R1-03 [medium, F, RESTRUCTURE] checkout_platform keeps a class parameter with one valid value
- Where: `crates/postgres/src/checkout.rs::WamnPostgres::checkout_platform`; `crates/postgres/src/checkout.rs::CheckoutErrorType::InvalidPlatformAuthority`; `crates/postgres/src/pool.rs::tests::a_platform_checkout_refuses_the_guest_authority`
- What: After the branch deleted DynamicSql, AuthorityClass has GuestSql and Platform only. checkout_platform still takes a class, every caller passes AuthorityClass::Platform, and a runtime refusal, an error variant and a unit test exist only to reject the one wrong value. The type system can remove the whole failure mode.
- Quote `crates/postgres/src/checkout.rs`: `        if class == AuthorityClass::GuestSql {`
- Action: Drop the class parameter: checkout_platform(project) calls checkout_class(AuthorityClass::Platform, ...). Delete InvalidPlatformAuthority and the refusal test. project_reads.rs passes nothing in its Platform arm.

### R10-01 [medium, F, TEST] Edge HTTP serving path has no test, and the only fixture route is refused
- Where: `services/edge/src/operation.rs::EdgeOperationHost::invoke_write`; `services/edge/src/operation.rs::EdgeLogged`; `services/edge/src/authenticator.rs::EdgeAuthenticator`; `services/edge/src/routing.rs`; `services/edge/tests/fixtures/edge-device/manifest.json`
- What: The branch moved the HTTP write loop into the edge host (invoke_write with EdgeLogged claim and settle) and kept HTTP serving for anonymous routes, but no test sends an HTTP request to the edge. The committed fixture has one attachment with modes pat and session, which EdgeAuthenticator always refuses, so no test or fixture can reach invoke_write, the claim replay, settle or rollback.
- Quote `services/edge/src/grants.rs`: `//! edge serves only anonymous HTTP routes and verifies no incoming tokens.`
- Quote `services/edge/src/operation.rs`: `    async fn invoke_write(`
- Action: Add an anonymous (modes none, no registered operation) attachment to the fixture manifest and one integration test that posts to it twice with one key and checks one call and a replayed answer; or, if no edge app will ever have such a route, remove HTTP serving from the edge.
- Planner: Ruled already (anonymous routes keep HTTP serving): add an anonymous fixture route and a test of the write loop.

### R10-02 [medium, F, TEST] Sample attempt limit and 404/405 stop are untested
- Where: `services/edge/src/samples.rs::SampleStore::retryable_failure`; `services/edge/src/forward.rs::Forwarder::send`; `services/edge/src/forward.rs::run`
- What: The ruled rules for I-03 (refuse a sample after 20 retryable answers) and I-04 (404 or 405 stops the forward) are new behaviour with no test at any tier. The refusal at the limit lives only in the SQL CASE of retryable_failure, which a store unit test over a temporary SQLite file can see without any service.
- Quote `services/edge/src/samples.rs`: `                refused_at = CASE WHEN attempts + 1 >= ? THEN ? END`
- Quote `services/edge/src/forward.rs`: `                StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED`
- Action: Add a SampleStore unit test that calls retryable_failure up to the limit and checks it returns true and the sample is refused only at the limit; add a forward integration case (the test platform answers 404) that checks forward.stopped is true and the sample stays pending.

### R10-03 [medium, F, DELETE] apps/edge_device is built for no consumer; the edge tests run a hand-copied bundle
- Where: `apps/edge_device`; `services/edge/tests/fixtures/edge-device`; `services/edge/tests/support/mod.rs::bundle`; `xtask/src/prepare_tests.rs::apps`
- What: After G-02 the edge tests read a committed fixture (component wasm, ingress.wasm, manifest.json, grants.json) and nothing builds or checks it from apps/edge_device or apps/guests/ingress; prepare_tests still builds apps/edge_device (every dir with wamn.k) and no test reads that output. A change to the edge_device source or to the ingress pin leaves the edge tests green on old bytes, and the ingress digest is now stated twice (apps/guests/ingress/ingress.wasm.sha256 and the fixture edge-release.json). The edge_device README says both that the tests load the fixture and that they load this bundle.
- Quote `services/edge/tests/support/mod.rs`: `    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/edge-device");`
- Quote `apps/edge_device/README.md`: `[Running tests](../../docs/operations/running-tests.md): The edge tests, which load this bundle.`
- Action: Choose one owner of the edge test bundle and record it in the fixture directory README line of services/edge.
- Planner: Fix: one source. Tests read the bundle xtask builds from apps/edge_device; delete the hand copy. If that conflicts with an earlier ruling, raise it.

### R10-04 [medium, F, DELETE] ConfirmAction is dead after its three callers were deleted
- Where: `apps/platform_ui/src/confirm-action.tsx::ConfirmAction`
- What: The branch deleted app-roles.tsx, app-users.tsx and role-users.tsx, the only importers of ConfirmAction, and still edited the file (errorMessage). git grep finds no other use, so the whole file is cruft.
- Quote `apps/platform_ui/src/confirm-action.tsx`: `export function ConfirmAction(props: { label: string; description: string; run: () => Promise<void> }) {`
- Action: Delete apps/platform_ui/src/confirm-action.tsx.

### R11-01 [medium, I, TEST] New journeys test control-route SQL logic at the kind tier
- Where: `tests/journeys/tests/control_logins.rs::connection_write_refuses_while_worker_holds_env_lock`; `tests/journeys/tests/request_path.rs::connection_copy_keeps_the_destination_credential`; `tests/journeys/tests/request_path.rs::deactivation_refuses_only_the_selected_connection`
- What: These branch-added journeys assert the deployment_in_progress refusal under the env advisory lock, the copy that keeps the destination credential, and the connection_inactive refusal. All three are control-service logic over the project database: credentials are now encrypted rows, and services/control already has container tests for connection administration (services/control/src/connections/tests/deactivation_live.rs). Test rule 1 puts them at the service tier. On kind they cost a full org, an env and a deploy each, and the lock test races a real deploy.
- Quote `tests/journeys/tests/control_logins.rs`: `            control_reply(org, "connection.write", input()).await`
- Quote `tests/journeys/tests/request_path.rs`: `        assert_eq!(answer["error"]["code"], "connection_inactive");`
- Action: Move the three cases into #[ignore] tests in services/control/src/connections/tests/ against the stand-in project database. Take the env lock with wamn_postgres::ENV_LOCK_SQL on a second connection. Delete the journeys.

### R11-02 [medium, F, TEST] Journey rebuilds an app workspace by editing manifests to work around a product gap
- Where: `tests/journeys/tests/installed_digest.rs::prepare_guest_workspace`
- What: To build a package outside apps/, the journey copies wit/ and four crates, removes the wamn-routes and wamn-jsonata lines from the apps workspace dependency table, adds the sha2 line from the root manifest, and runs cargo metadata. CLAUDE.md says test code must not compensate when the product cannot drive a step: that must be filed as a product gap. Any new path dependency in apps/Cargo.toml breaks this journey, and the passing journey does not prove that a client can build a package.
- Quote `tests/journeys/tests/installed_digest.rs`: `        .filter(|line| !line.starts_with("wamn-routes =") && !line.starts_with("wamn-jsonata ="))`
- Quote `tests/journeys/tests/installed_digest.rs`: `        .find(|line| line.starts_with("sha2 = "))`
- Action: File a bead against wamn build for out-of-tree packages. Then use a fixture inside the apps workspace (like the rollback variants in xtask prepare-tests), or let the product build the copied package, and delete the manifest editing.

### R2-02 [medium, F, EDIT] A failed unsuspend can report success for a Job that stays suspended forever
- Where: `crates/kubernetes/src/job.rs::submit`; `crates/kubernetes/src/job.rs::manifest`
- What: The branch now creates operation Jobs suspended and unsuspends them with a patch. If that patch fails and the follow-up GET fails, or the Job is still suspended and the conditional delete fails, submit falls through to Ok and control reports the Job name as started. A Job that stays suspended never starts, its activeDeadlineSeconds timer does not run while suspended and ttlSecondsAfterFinished never applies, so it and its input ConfigMap stay forever, count against the env Job quota, and observe shows it pending indefinitely.
- Quote `crates/kubernetes/src/job.rs`: `        "spec":{"suspend":true, "backoffLimit":0, "activeDeadlineSeconds":INSTALL_DEADLINE.as_secs(),`
- Quote `crates/kubernetes/src/job.rs`: `        let patch = json!({"metadata":{"uid":uid},"spec":{"suspend":false}});`
- Quote `crates/kubernetes/src/job.rs`: `    Ok(json!({"job":name}))`
- Action: Return Ok only when the patch succeeded or a GET proves suspend is false for the same UID; in every other case return the start error (after a best-effort delete with the UID precondition).
- Planner: Verified. Fix: return an error unless a GET confirms the Job is not suspended; never return Ok while the start is unknown.

### R2-03 [medium, F, EDIT] env create never recovers a pending env-boundary release
- Where: `crates/platform-install/src/env_install.rs::create`; `crates/platform-install/src/org_install.rs::OrgInstaller::install_release`
- What: The branch moved the env boundary into the new env-boundary Helm release, but env create calls helm upgrade --install without helm::recover_pending, unlike the org path. If a previous run is interrupted while Helm holds the release in pending-install or pending-upgrade, every retry fails with Helm's 'another operation is in progress', although the error text tells the operator to rerun env create.
- Quote `crates/platform-install/src/env_install.rs`: `        // Helm records a pending release before it changes the boundary.`
- Quote `crates/platform-install/src/org_install.rs`: `            helm::recover_pending(&self.target, &storage, ORG_RELEASE, helm::Wait::Provision)`
- Action: Call helm::recover_pending(&target, &storage, &release, helm::Wait::Provision) before the env-boundary helm::upgrade, as install_release does for the org release.
- Planner: Verified. Fix: call helm::recover_pending before the env-boundary upgrade, as the org path does.

### R2-04 [medium, F, RESTRUCTURE] Host HTTP port and excluded IPv4 ranges are written in several places
- Where: `deploy/charts/platform/values.yaml::workloadNetwork`; `deploy/charts/platform/values.schema.json::workloadNetwork`; `services/host/src/host.rs::http_addr (outside scope)`
- What: The branch made workloadNetwork a platform value, but the schema pins both members with const, so they cannot change. The port 9191 now lives in values.yaml, the schema const and the host's code default, and the eleven excluded ranges live in values.yaml and the schema const. This breaks one owner per fact, and the value is really a constant passed through four charts and Rust structs.
- Quote `deploy/charts/platform/values.schema.json`: `          "const": 9191`
- Quote `deploy/charts/platform/values.yaml`: `  hostHttpPort: 9191`
- Quote `services/host/src/host.rs`: `    #[arg(long, default_value = "0.0.0.0:9191")]`
- Action: Pick one owner: either keep the constants in Rust (wamn_registry or the host crate) and have Rust write them into the chart values it already renders, or keep them in values.yaml only and drop the schema const copies.

### R2-05 [medium, F, RESTRUCTURE] Charts restate Secret, ServiceAccount and ConfigMap names that Rust also defines
- Where: `deploy/charts/org/templates/_control.tpl::org.controlLoginSecret`; `crates/platform-install/src/provision_org.rs::CONTROL_SECRET`; `deploy/charts/infrastructure/templates/network-policies.yaml`; `deploy/charts/infrastructure/templates/system-database.yaml`; `crates/platform-install/src/org_install.rs::SYSTEM_SQL_CONFIG`
- What: The audit item P-06 moved controlName and controlAccount to Rust-supplied values, but the branch added a new chart helper that hard-codes the control login Secret name, which the SQL Job patches by the separate Rust constant. The infrastructure chart repeats wamn-org-sql and wamn-env-sql twice (Rust SQL_ACCOUNT and ENV_SQL_COMPONENT) and the tpl repeats wamn-system-sql (Rust SYSTEM_SQL_CONFIG). A rename on one side breaks login publication or database access with no build error.
- Quote `deploy/charts/org/templates/_control.tpl`: `wamn-control-db`
- Quote `crates/platform-install/src/provision_org.rs`: `pub const CONTROL_SECRET: &str = "wamn-control-db";`
- Quote `deploy/charts/infrastructure/templates/network-policies.yaml`: `                values: [{{ $system.sqlName }}, wamn-org-sql, wamn-env-sql]`
- Action: Pass the control login Secret name in org values from CONTROL_SECRET (as done for controlName), and pass the SQL Job component names to the infrastructure chart as values from the Rust constants, or make the chart the owner and have Rust read the name from wamn-org-inputs.

### R3-01 [medium, F, EDIT] env apply can lose the env lifecycle lock during fill
- Where: `crates/env/src/env_sql_effects.rs::fill`; `crates/env/src/env_fill.rs::fill`; `crates/env/src/registry/lifecycle_lock.rs::LifecycleLock::start`
- What: The lock session sets idle_session_timeout to 5 s, and the heartbeat waits for the client mutex. env_sql_effects::fill holds that mutex for the whole env_fill::fill call, and the branch now commits the system transaction before the project write, so the system session sits idle outside a transaction during the project read and the project write. If those take more than 5 s (many users, or row-lock waits behind control's write_apps), PostgreSQL ends the session, the advisory lock is released while env apply still runs, and another verb can take it before the heartbeat reports the loss.
- Quote `crates/env/src/registry/lifecycle_lock.rs`: `sqlx::raw_sql("SET idle_session_timeout = '5s'")`
- Quote `crates/env/src/env_sql_effects.rs`: `&mut *system.client().await,`
- Quote `crates/env/src/env_fill.rs`: `system.commit().await?;`
- Action: In env_sql_effects::fill, give env_fill::fill its own connection from platform.system_transaction_url (as services/control/src/retention.rs does with its pool) instead of the lifecycle-lock client.
- Planner: Verified: idle_session_timeout 5s on the lock session, and fill holds the lock client mutex (heartbeat blocked) while it writes the project. Fix: fill opens its own system connection; the lock connection is not used for fill.

### R3-02 [medium, F, RESTRUCTURE] env apply derives publication schemas again from the package registry
- Where: `crates/env/src/env/lifecycle.rs::configure_project`; `crates/env/src/env/ensure.rs::publication_schemas`; `crates/env/src/env/ensure.rs::installed_manifests`; `crates/env/src/env/operation.rs::publication_schemas`
- What: Per the ruling, deploy saves the publication schemas in the registry (update_capture writes applied.schemas). env apply ignores the stored value: it opens every installed package from the OCI registry and builds the schema list again, then overwrites applied.schemas. The schema-from-manifests logic now exists twice (ensure::publication_schemas and operation::publication_schemas), and env apply of a configured project fails if the package registry cannot be reached.
- Quote `crates/env/src/env/lifecycle.rs`: `resources::publication_schemas(platform, lock, document).await?`
- Quote `crates/env/src/env/ensure.rs`: `let installed = env_sql_effects::installed_packages_in_database(&owner)`
- Action: In configure_project, take schemas from env_sql_effects::read_project_applied when its instance matches (else empty), and delete ensure::publication_schemas and ensure::installed_manifests.
- Planner: Verified against ruling: deploy stores the publication schemas; env apply must read them from the stored settings, and the second publication_schemas copy goes.

### R3-03 [medium, F, DELETE] Public items that exist only for integration tests
- Where: `crates/env/src/project_setup.rs::catalog_schema_sql`; `crates/env/src/project_setup.rs::APP_SCHEMA_SQL`; `crates/env/src/project_setup.rs::stable_surface_sql`; `crates/env/src/project_setup.rs::install_project`; `crates/env/src/project_setup.rs::privilege_sql`; `crates/env/src/project_setup.rs::ensure_project_roles_sql`; `crates/env/src/apply_package.rs::apply_package`; `crates/env/src/apply_package.rs::ApplyPackageRequest`; `crates/env/src/registry/deployment.rs::Registration`; `crates/env/src/registry/deployment.rs::record_project`; `crates/env/src/registry/configuration.rs::retain_integrations`; `crates/env/src/env_registry.rs::record_project_env`; `crates/env/src/env_sql.rs::select_event_reader_origin_sql`; `crates/env/src/capture_sql.rs::cdc_schema_sql_bundle`; `crates/env/src/project_migration.rs::grant_model_schema_access`
- What: Each item has product callers only inside wamn-env; outside the crate only tests use it (crates/env/tests/*, test-support/infrastructure/database.rs, tests/journeys). The branch added or reshaped several of them (catalog_schema_sql, install_project, Registration, record_project, stable_surface_sql, select_event_reader_origin_sql), so they break the rule that no public item exists only for tests.
- Quote `crates/env/src/project_setup.rs`: `pub fn catalog_schema_sql() -> &'static str {`
- Quote `crates/env/src/project_setup.rs`: `pub fn stable_surface_sql(family: WorkloadRoleFamily) -> Option<String> {`
- Action: Make each item pub(crate) and move the tests that use them into in-crate #[cfg(test)] modules, or drive them through the product entry points (configure, apply).

### R4-02 [medium, F, TEST] New package unpack and migration rules have no test
- Where: `crates/release/src/release_package.rs::unpack_artifact`; `crates/release/src/package_source.rs::read_migrations`; `crates/release/src/release_package/plan.rs::migration_path`
- What: The branch changed how a package is opened and read. It removed the repack-to-digest check and added an annotation-to-document identity check. It now refuses symlinks, non-UTF-8 names and duplicate tar entries, and accepts only files directly inside migrations/ or history/. It also deleted every test in release_package.rs. Nothing tests the new refusals, so a regression in the only check that ties the pulled artifact to its package identity would pass CI.
- Quote `crates/release/src/release_package.rs`: `        "package artifact {digest} annotations must match the package document identity {tag}"`
- Quote `crates/release/src/release_package/plan.rs`: `        "migration entry {} must be directly inside migrations/ or history/",`
- Action: Add unit tests in release_package.rs: unpack_artifact refuses mismatched id/version annotations, a nested or duplicate migration entry. Add one in package_source.rs: read_migrations refuses a symlink and skips a subdirectory.

### R4-03 [medium, F, RESTRUCTURE] push_web_artifact copies credential resolution
- Where: `crates/release/src/web_artifact.rs::push_web_artifact`; `crates/oci/src/package_artifact/mod.rs::PackageRegistry::resolve_credentials`
- What: The branch added PackageRegistry::resolve_credentials and made Repository::open use it, but push_web_artifact still parses the base and reads the auth file itself. This second copy ignores registry.credentials, so a caller that supplies credentials (as deploy_packages does with metadata tokens) would push anonymously or fail.
- Quote `crates/release/src/web_artifact.rs`: `        let credentials = read_registry_credentials(&registry.registry_auth_file, base.registry())?;`
- Action: Replace the closure body with Repository::open(registry, &packed.tag) and drop the read_registry_credentials import.

### R4-04 [medium, F, EDIT] Error code wire names are written twice
- Where: `crates/package/src/manifest.rs::AccessOperationErrorLiteral`; `crates/package/src/manifest.rs::OperationErrorDetailKey::as_str`
- What: AccessOperationErrorLiteral derives Deserialize with rename_all snake_case but serializes through a hand-written as_str table. OperationErrorDetailKey derives both serde traits and adds a second as_str table. Both are new in the branch. One wire shape has two owners: if a variant name and its table entry drift, a manifest written by the build no longer parses on read.
- Quote `crates/package/src/manifest.rs`: `            Self::InvalidInput => "invalid_input",`
- Quote `crates/package/src/manifest.rs`: `            Self::Field => "field",`
- Action: Keep one spelling per enum: implement Serialize and Deserialize from the as_str table (from_literal matches the table), and drop the serde rename_all derives.

### R5-01 [medium, F, RESTRUCTURE] System transaction stays open while control connects to and writes project databases
- Where: `services/control/src/control_route.rs::ControlRoutes::write_apps`; `services/control/src/control_route.rs::write_app`; `services/control/src/control_route/users.rs::first_owner`
- What: write_apps opens a system transaction, takes the membership lock, and then write_app opens a new connection to each project database and commits there before the system transaction ends. The branch adds the same shape in first_owner, which holds a provisioning transaction on the system pool across the project connect and write. This breaks the rule that no second-database call runs inside an open transaction; one slow project database holds a system connection and the membership lock for the connect timeout per environment. wamn_env::env_fill::fill already does the same projection by reading under the lock, committing, and then writing the project database.
- Quote `services/control/src/control_route.rs`: `        let mut system = self.control.begin().await.map_err(anyhow::Error::from)?;`
- Quote `services/control/src/control_route.rs`: `    let mut client = wamn_postgres::connect(login).await?;`
- Quote `services/control/src/control_route/users.rs`: `            wamn_postgres::provisioning_transaction::provisioning_transaction(&mut system).await?;`
- Action: Owner decides. If the rule wins: read the authority under the lock, commit, then write the project database (as env_fill::fill does), and rely on the 60 s reconcile for a revoke that lands in between.
- Planner: Ruling D-1 (see top).

### R5-02 [medium, F, RESTRUCTURE] Control identity CA path is now both a chart value and a Rust constant
- Where: `services/control/src/lib.rs::Configuration`; `services/control/src/lib.rs::serve`; `services/control/src/platform.rs::worker_job`
- What: The branch replaced the code constant with Configuration.identity_ca (an Option that fails at start when absent), and the org chart now renders a fixed path into settings.json. The worker Job built by the same crate still mounts and reads the path from wamn_identity_client::IDENTITY_CA, which has the same value. A fixed mount path is a constant process flag, so it has two owners and an extra failure mode.
- Quote `services/control/src/lib.rs`: `    identity_ca: Option<PathBuf>,`
- Quote `deploy/charts/org/templates/control.yaml`: `{{- $identityCa := "/etc/identity-ca/ca.crt" }}`
- Quote `crates/identity-client/src/lib.rs`: `pub const IDENTITY_CA: &str = "/etc/identity-ca/ca.crt";`
- Action: Use wamn_identity_client::IDENTITY_CA in serve. Delete the identity_ca field and the chart key, and let the chart mount at that one path.

### R5-03 [medium, F, TEST] Conditions cache has no unit test
- Where: `crates/event/src/matching.rs::Conditions::matches`; `crates/event/src/matching.rs::Conditions::expression`
- What: The branch replaced a per-call compile with a per-workflow cache that is invalidated by version and source text, and retain_enabled prunes it. matching.rs has no tests, and no other test calls Conditions. If the cache reused a stale expression after a condition edit, data-change workflows would admit or skip the wrong events with no signal. The depth-16, project and missing-old-image refusals are also untested at the unit tier.
- Quote `crates/event/src/matching.rs`: `pub struct Conditions(Mutex<HashMap<Box<str>, CompiledCondition>>);`
- Action: Add unit tests in matching.rs: a changed source recompiles, retain_enabled drops absent workflows, lineage depth 16 refuses, another project returns false, and a condition that reads old refuses an insert.

### R6-01 [medium, I, EDIT] Bulk authority copy can undo a revoke that a control route already wrote
- Where: `crates/env/src/env_fill.rs::fill (outside scope)`; `crates/identity/src/identity/app.rs::write_project_authority`
- What: fill reads each principal's authority, commits the system transaction (releasing the membership locks), then writes the project rows with write_project_authority. A control-route revoke that commits and projects between those two steps is overwritten: write_user sets active = true again and project_administration restores admin from the stale read, until the next fill. The B2-03 ruling priced this as 'a change waits for the next fill'; the real cost is a revoke that took effect and is then reversed.
- Quote `crates/env/src/env_fill.rs`: `    system.commit().await?;`
- Quote `crates/identity/src/identity/app.rs`: `//! membership lock across project writes. Bulk reconciliation releases the`
- Action: Owner confirms the ruled cost with its true effect, or adds a guard in the project transaction.
- Planner: Ruling D-1 (see top).

### R6-02 [medium, F, TEST] Changed session key rotation has no test
- Where: `crates/identity/src/identity/session_keys.rs::rotate_session_keys`; `crates/identity/src/identity/session_keys.rs::activate_session_key_if_current`
- What: The branch makes rotation replace a missing active key (active_kid NULL after remove_compromised_session_key), skip pending keys without private material, and activate with expected = None. Nothing in the repo calls rotate_session_keys or remove_compromised_session_key except the binary, so the recovery path after a key removal is untested at every tier.
- Quote `crates/identity/src/identity/session_keys.rs`: `WHERE s.issuer = $1 AND (s.active_kid IS NULL OR`
- Action: Add one #[ignore] container test in crates/identity: initialize a key, remove it, run rotate_session_keys (new key inserted, not active), age published_at past 330 s, run again, assert the new kid is active and the removed key cannot come back.

### R6-05 [medium, F, RESTRUCTURE] Const SQL scanner reads one copy of principal UUIDs that SQL still repeats
- Where: `crates/principal/src/platform.rs::seed_id`; `crates/principal/src/platform.rs::PlatformComponent::principal_id`
- What: The branch replaces UUIDv5 derivation with an 80-line const SQL tokenizer over include_bytes of deploy/sql files in a portable crate. The wamn:provisioning UUID still appears in app-schema.sql (3), system-schema.sql (3) and record-history.sql (1), and Provisioning and ApplyPackage are read only from app-schema.sql, so a system-schema copy can change without any build error. One owner per fact is still not met.
- Quote `crates/principal/src/platform.rs`: `const PROJECT_SCHEMA: &[u8] = include_bytes!("../../../deploy/sql/app-schema.sql");`
- Quote `deploy/sql/system-schema.sql`: `    ('wamn:provisioning', '770df186-ac15-579e-b46b-c297cae2011b'),`
- Quote `deploy/sql/record-history.sql`: `SELECT pg_get_userbyid(datdba), '770df186-ac15-579e-b46b-c297cae2011b'::uuid`
- Action: Owner picks the single owner of the platform principal UUIDs.
- Planner: Ruling D-3 (see top).

### R7-01 [medium, F, EDIT] Runtime S3 client follows redirects past the address policy
- Where: `crates/storage/src/client.rs::s3_builder`; `crates/storage/src/client.rs::S3Dns`; `crates/storage/src/client.rs::health`
- What: The runtime S3 client checks addresses only in S3Dns and keeps the reqwest default redirect policy (Policy::limited(10)); hyper-util skips the resolver for an IP-literal host, so a 3xx from the configured endpoint to http://10.x.x.x/ or 169.254.169.254 reaches an address permits_cloud_address refuses, and get-data hands that body to the guest. The probe path sets Policy::none(), so only health checks are protected. The two paths also apply different rules: the probe refuses an endpoint if any resolved address is refused, the runtime filters to the permitted ones.
- Quote `crates/storage/src/client.rs`: `                .with_dns_resolver(Arc::new(S3Dns { permits_address }))`
- Quote `crates/storage/src/client.rs`: `            .redirect(reqwest::redirect::Policy::none())`
- Action: Build the runtime S3 client with the same custom HttpConnector as the probe (no redirects, DNS through the address policy) and use one address rule for both paths.
- Planner: Verified: the probe sets Policy::none, the run-time client does not. Fix: the run-time S3 client follows no redirects, and the probe and the run-time path use one address rule.

### R8-01 [medium, F, RESTRUCTURE] Declared refusals have two wire representations
- Where: `crates/app/src/native_routes.rs::Refusal`; `crates/app/src/native_routes.rs::Refusal::declared`; `services/host/src/host/app_route.rs::declared (outside scope)`
- What: The branch made Refusal generic so control returns the typed DeclaredRefusal enum while host app routes build the same {code, detail} shape from string literals through Refusal::<Value>::declared. The codes (role_not_found, admin_fixed, counter_not_found, ...) are now owned by DeclaredRefusal, by the host literals and by the route refusal lists; a host typo yields an undeclared code with no compile error.
- Quote `crates/app/src/native_routes.rs`: `pub enum Refusal<D = DeclaredRefusal> {`
- Quote `crates/app/src/native_routes.rs`: `impl Refusal<Value> {`
- Quote `services/host/src/host/app_route.rs`: `        AdministrationRefusal::RoleNotFound { .. } => ("role_not_found", "role"),`
- Action: Map host AdministrationRefusal and CounterSetRefusal to DeclaredRefusal variants; delete the D parameter, Refusal::declared and the TryFrom<DeclaredRefusal> for Value impl.

### R9-02 [medium, F, DELETE] PreparedSource::describe_manifest is public only for tests
- Where: `crates/codegen/src/build.rs::PreparedSource::describe_manifest`; `crates/codegen/src/build.rs::DescribedColumn`; `crates/codegen/src/build.rs::DescribedStatement`
- What: A1-03 deleted compile_manifest because only tests called it; the branch added describe_manifest in its place, and its only callers are tests (tests/connection_declarations.rs, tests/manifest_authoring.rs, tests/internal/platform_generation.rs, the authoring.rs test module). The pub re-export of DescribedColumn and DescribedStatement exists only for that signature; no crate outside codegen names either type.
- Quote `crates/codegen/src/build.rs`: `    pub fn describe_manifest(`
- Quote `crates/codegen/src/build.rs`: `pub use crate::describe::{DescribedColumn, DescribedStatement};`
- Action: Delete describe_manifest and the re-export; move the two integration test files into the crate (tests/internal like the others) and call build::apply_statement_types there, or drive them through generate_prepared.

### R9-03 [medium, F, RESTRUCTURE] HTTP guests still copy helpers and the status table
- Where: `apps/guests/http-page/src/lib.rs::required_string`; `apps/guests/http-request/src/lib.rs::required_string`; `apps/guests/http-page/src/lib.rs::response_error`; `apps/guests/http-request/src/lib.rs::response_error`; `apps/guests/http-page/src/lib.rs::retry_after_ms`; `apps/guests/http-request/src/lib.rs::retry_after_ms`
- What: Q-http was ruled and http-common.rs now holds three helpers, but required_string, response_error and retry_after_ms are still byte-identical in both lib.rs files, and the 429/408/5xx/4xx status table is written twice. The next change to one status rule can again reach only one guest.
- Quote `apps/guests/http-request/src/lib.rs`: `        408 | 500..=599 => Err(NodeError::Retryable(response_error(&response))),`
- Quote `apps/guests/http-page/src/lib.rs`: `            408 | 500..=599 => return Err(NodeError::Retryable(response_error(&response))),`
- Action: Move required_string, response_error, retry_after_ms and one classify_status(&Response) -> Result<(), NodeError> into apps/guests/http-common.rs and call it from both guests.

### R1-04 [low, F, DELETE] Destroyed-connection counter is written but never read
- Where: `crates/postgres/src/pool.rs::WamnPostgres::destroyed`; `crates/postgres/src/pool.rs::WamnPostgres::destroyed_connections`; `crates/postgres/src/pool.rs::destroy_connection`; `crates/postgres/src/connection_guard.rs::ConnectionGuard`
- What: destroy_connection increments an Arc<AtomicU64> that is threaded through ConnectionGuard, the plugin transaction state and the connection crate. No code or test calls load on it; the doc says it exists for chaos-acceptance-test observability. The branch edited pool.rs and kept it.
- Quote `crates/postgres/src/pool.rs`: `    /// Connections destroyed instead of repooled (chaos-acceptance-test observability).`
- Action: Delete the counter, destroyed_connections() and the counter arguments; keep destroy_connection(obj) as obj.detach().

### R1-05 [low, F, DELETE] registry.project_env.secret_name and secret_namespace are write-only
- Where: `deploy/sql/system-schema.sql::registry.project_env`; `deploy/sql/apply-grants.sql`; `crates/env/src/registry/deployment.rs`
- What: Both columns are inserted and updated but no query reads them; every consumer derives the name with wamn_registry::name::project_env_secret_name from the triple. The branch rewrote their comment (now a ConfigMap, so the column name is also wrong) and re-edited their UPDATE grant. Two owners of one name fact.
- Quote `deploy/sql/system-schema.sql`: `    secret_name      text NOT NULL,`
- Action: Drop both columns, their grants and the Registration fields; keep project_env_secret_name as the one owner.

### R1-06 [low, F, RESTRUCTURE] Grants of one role are split across files and duplicated
- Where: `deploy/sql/apply-grants.sql`; `deploy/sql/system-schema.sql::authority_grants`; `deploy/sql/system-schema.sql::identity_issuer_grants`; `deploy/sql/system-schema.sql::nats_user_grants`; `deploy/sql/system-schema.sql::identity_membership_read`; `deploy/sql/identity-issuer-grants.sql`; `deploy/sql/system-reader-grants.sql`
- What: The branch created per-role grant files but left part of each role's grants in system-schema.sql behind to_regrole checks. wamn_apply gets is_project_admin/has_project_access EXECUTE in both apply-grants.sql and system-schema.sql. Issuer grants sit in identity-issuer-grants.sql plus three system-schema blocks; system reader grants sit in system-reader-grants.sql plus $identity_membership_read$.
- Quote `deploy/sql/system-schema.sql`: `    FOREACH reader IN ARRAY ARRAY['wamn_control','wamn_system','wamn_apply'] LOOP`
- Quote `deploy/sql/apply-grants.sql`: `GRANT EXECUTE ON FUNCTION identity.is_project_admin(uuid,text,text), identity.has_project_access(uuid,text,text,text) TO wamn_apply;`
- Action: Move every issuer, system reader and apply grant out of system-schema.sql into its role file; keep system-schema.sql for objects only.

### R1-07 [low, F, RESTRUCTURE] Platform principal UUIDs are still copied across SQL files
- Where: `deploy/sql/app-schema.sql`; `deploy/sql/system-schema.sql`; `deploy/sql/record-history.sql::wamn_authority.current_identity`
- What: Rust now reads principal ids from the seed rows, but SQL repeats them: the provisioning UUID appears 9 times in 3 files and apply-package 5 times, including a CASE in current_identity that maps the apply-package UUID to its operation name. A changed seed row leaves the other copies stale.
- Quote `deploy/sql/record-history.sql`: `                   WHEN '7695180f-4b9a-581f-84ef-d7e9cdbd2b77'::uuid THEN 'wamn:apply-package'`
- Action: Reference the seed rows from SQL (for example a lookup on display_name or one SQL constant function) instead of literal copies; keep literals only in the seed VALUES list.

### R1-08 [low, F, RESTRUCTURE] Two valid_connection_name functions with different rules
- Where: `crates/registry/src/name.rs::valid_connection_name`; `crates/package/src/manifest.rs::valid_connection_name`
- What: The branch moved the registry function into name.rs. It accepts '_' while the package function of the same name refuses '_'. One name, two meanings; control and env use the registry rule for names that packages declare with the other rule.
- Quote `crates/registry/src/name.rs`: `pub fn valid_connection_name(name: &str) -> bool {`
- Action: Keep one rule in one crate, or rename the two to say what each validates (environment connection name vs WIT connection label).

### R1-09 [low, F, RESTRUCTURE] Server CA rule repeated in four places
- Where: `crates/postgres/src/database.rs::configuration`; `crates/postgres/src/database.rs::capture_configuration`; `crates/postgres/src/migration_scope.rs::project_configuration`; `crates/identity/src/platform_login.rs`
- What: The branch made the login certificate Secret the source of the server CA, then wrote that rule again after each credentials.name change. The identity copy is outside scope.
- Quote `crates/postgres/src/migration_scope.rs`: `    config.server_ca.name.clone_from(&config.credentials.name);`
- Action: Add one ConnectionConfig method that sets the login certificate and the CA together, and call it from all four places.

### R1-10 [low, F, RESTRUCTURE] connect_options duplicates the file-or-literal input rule
- Where: `crates/postgres/src/connection_options.rs::connect_options`; `crates/postgres/src/connection_options.rs::configuration`
- What: connect_options now inlines an async copy of configuration(): read the input as a file when it starts with '/'. configuration() keeps the blocking copy for migration_scope and pool resolution.
- Quote `crates/postgres/src/connection_options.rs`: `    let input = if input.starts_with('/') {`
- Action: Keep one helper (async) and use it in both places.

### R1-11 [low, F, DOC] History and plan ids remain in product comments
- Where: `crates/postgres/src/pool.rs`; `crates/registry/src/name.rs`; `crates/schema/src/ir.rs`
- What: Seven lines in three touched files still carry history or ids: pool.rs '(plan 2.3)' and 'chaos-acceptance-test observability'; name.rs '(wamn-q3n.7)', 'the retired 2.3 project-only name', 'T3 trials pool'; ir.rs '(wamn-10yt.36)' and '(wamn-10yt.54)'.
- Quote `crates/postgres/src/pool.rs`: `/// (plan 2.3); the pool and statement timeout are per-project so`
- Action: Rewrite these comments to state current behaviour only.

### R1-12 [low, F, DOC] Write-log comment copies the in-progress window
- Where: `deploy/sql/app-schema.sql::platform.write_log`
- What: The comment states 35 seconds, which is MAX_HOST_CALL_DURATION plus CLAIM_CLOCK_SKEW in crates/plugin/src/operation_sql/write_log.rs. A change to either constant makes the schema comment wrong.
- Quote `deploy/sql/app-schema.sql`: `-- through 35 seconds after the claim began. After that, it returns 'outcome-unknown'.`
- Action: Name the rule (host call limit plus clock skew) instead of the number.

### R10-05 [low, F, DELETE] Operator decision of samples resolve is parsed and thrown away
- Where: `services/edge/src/samples.rs::OperatorDecision`; `services/edge/src/refusals.rs::run`; `services/edge/src/refusals.rs::USAGE`
- What: The branch dropped resolved_basis and now deletes the sample and its claim on resolve, so the required decision argument is only validated and echoed to stdout; it is stored and logged nowhere. The enum, its ALL table, Display, FromStr and the usage text exist for an argument with no effect.
- Quote `services/edge/src/refusals.rs`: `                let basis: OperatorDecision = basis.parse()?;`
- Quote `services/edge/src/samples.rs`: `    pub async fn resolve(&self, key: &str) -> anyhow::Result<()> {`
- Action: Delete OperatorDecision and make the command `samples resolve <sample_key>`; or, if the decision must be kept, log it with tracing at resolve.

### R10-06 [low, F, DELETE] Outcome variant partiallyCompleted and retryRefusal are never produced
- Where: `web/runtime/src/wire.ts::Outcome`; `web/runtime/src/transport.ts::uncertain`; `apps/platform_ui/src/host-client.ts::outcomeMessage`
- What: The branch deleted the only producer of status partiallyCompleted in transport.ts, and every uncertain() call passes one argument, so retryRefusal is always null. The wire type keeps both, and outcomeMessage keeps a branch that cannot run.
- Quote `web/runtime/src/wire.ts`: `      readonly status: "partiallyCompleted";`
- Quote `apps/platform_ui/src/host-client.ts`: `  return 'The operation completed in part: ${JSON.stringify(outcome.failedOutcome)}';`
- Action: Delete the partiallyCompleted variant and the retryRefusal member and parameter, and the last line of outcomeMessage.

### R10-07 [low, F, DELETE] Orphan describe cache of the deleted edge_samples package
- Where: `apps/edge_samples/.wamn/describe/v2.json`
- What: The branch deleted apps/edge_samples but kept, and even rewrote, its describe cache; the codegen cache file is now describe.json, so v2.json is read by nothing. apps/modbus_reader/.wamn/describe/v2.json (outside scope) is the same.
- Quote `crates/codegen/src/describe_cache.rs`: `const FILE: &str = "describe.json";`
- Action: Delete apps/edge_samples/.wamn and apps/modbus_reader/.wamn, and stop the describe-evidence update from touching directories without wamn.k.

### R10-08 [low, F, DELETE] Edge document public items with no user outside the crate
- Where: `crates/edge-document/src/lib.rs`; `crates/edge-document/src/serving_manifest.rs::ServingManifest::host_attachment`; `crates/edge-document/src/serving_manifest.rs::ServingManifest::served_attachment`
- What: MAX_SERVING_MANIFEST_BYTES, UNSUPPORTED_SERVING_MANIFEST_VERSION_REFUSAL and ServedAttachment are re-exported and host_attachment and served_attachment are pub, but git grep finds uses only inside the crate (AdmittedServingManifest::auth_policy). They are public API with no caller.
- Quote `crates/edge-document/src/lib.rs`: `    AdmittedServingManifest, MAX_SERVING_MANIFEST_BYTES, RELEASE_MANIFEST_FILE_NAME,`
- Action: Drop the three re-exports and make host_attachment, served_attachment and ServedAttachment private.

### R10-09 [low, F, TEST] Failed device call and SIGTERM stop have no assertion
- Where: `services/edge/tests/device.rs::the_device_stores_one_sample_per_accepted_frame`; `services/edge/tests/support/mod.rs::Edge::stop`
- What: The device test writes a blank frame that the operation refuses but never asserts the new failed_calls counter or that the claim was released (I-02). The SIGTERM stop added in main.rs (I-16) is never exercised; Edge::stop sends SIGINT.
- Quote `services/edge/tests/device.rs`: `        .write_all(b"0123456789ABCDEFGHIJ\n12.5 kg\r\n   \n  13.0 kg\n")`
- Quote `services/edge/tests/support/mod.rs`: `        kill_process(Pid::from_child(&self.child), Signal::INT).expect("interrupt wamn-edge");`
- Action: Assert device.failed_calls == 1 and that the claim table holds only the two sample claims; send Signal::TERM in Edge::stop.

### R10-10 [low, F, RESTRUCTURE] Cloud release crate links the edge document crate for one struct
- Where: `crates/edge-document/src/serving_manifest.rs::ServingRelation`; `crates/release/src/publish_release.rs (outside scope)`
- What: After I-13 moved route projection to wamn-routes, crates/release still depends on wamn-edge-document only for ServingRelation, so the cloud deploy path owns a type of the edge document crate.
- Quote `crates/release/src/publish_release.rs`: `use wamn_edge_document::ServingRelation;`
- Action: Give crates/release its own relation pair (or a wamn-routes type, since route_definition takes (schema, relation) pairs) and drop its wamn-edge-document dependency.

### R10-11 [low, F, DOC] Platform UI README states a wfe-source build path the config does not use
- Where: `apps/platform_ui/README.md`
- What: The branch rewrote this README and the Vite config, but kept the sentence that Vite compiles wfe from source without a wfe build. vite.config.ts sets no wfe-source condition and every script runs wfe:build first.
- Quote `apps/platform_ui/README.md`: `Vite uses the 'wfe-source' export condition, so it compiles the pinned source without a separate wfe build.`
- Quote `apps/platform_ui/vite.config.ts`: `      conditions: ["browser", "development|production"],`
- Action: State what the build does: the scripts build wfe first, and only tsc uses the wfe-source condition.

### R11-03 [low, F, EDIT] Journeys copy product facts: env lock key and system Pooler names
- Where: `tests/journeys/tests/control_logins.rs::wait_for_worker_lock`; `tests/journeys/tests/common/cluster/pooler.rs::ready_pooler`; `tests/journeys/tests/common/cluster/pooler.rs::Pooler::login`
- What: wait_for_worker_lock repeats the key expression of wamn_postgres::ENV_LOCK_SQL. The Pooler helpers build the chart-owned names wamn-pg-<family> and their Service DNS by hand. The product reads the Pooler host from the org inputs (controlDatabaseHost). The branch's own CLAUDE.md rule says journeys use product names. If the lock key changes, the test waits 300 s and then fails without naming the cause.
- Quote `tests/journeys/tests/control_logins.rs`: `                          = hashtextextended('wamn-env/' || $1 || '/' || $2, 0)`
- Quote `tests/journeys/tests/common/cluster/pooler.rs`: `    let name = format!("wamn-pg-{family}");`
- Action: Delete wait_for_worker_lock together with finding R11-01. Read the Pooler hosts from the wamn-org-inputs ConfigMap fields that the product uses.

### R11-04 [low, F, DOC] Rulings, ids and plan pointers in documents and journey comments
- Where: `docs/structure.md`; `docs/architecture/data-access.md`; `tests/journeys/tests/common/mod.rs`; `tests/journeys/tests/isolation.rs`; `tests/journeys/support/cluster.rs`
- What: structure.md (rewritten by the branch) cites 'the owner ruling on B1-02 and D1-08' and delegates 3 facts to plan/review-restructure.md. data-access.md, which the branch rewrote, keeps 2 '(owner ruling 2026-10-2x)' tags and 'C4 covers GCS and S3. C10 owns disk stores'. Journey comments cite ruling ids 9 times (C2, C3, C6, C7, C9, C11, 'Epic 15 ruling C9') in 3 files. Total: 15 sites in 5 files.
- Quote `docs/structure.md`: `The owner ruling on B1-02 and D1-08 lets the operation Job upgrade the project chart and its environment host. The Job is trusted for the whole environment.`
- Quote `tests/journeys/tests/common/mod.rs`: `/// The number of tests that hold an org and environment at one time (Epic 15 ruling C9).`
- Action: State each fact as current behaviour and delete the ruling, date and id text. Move the plan-owned grant and workflow facts into structure.md or delete the pointers.

### R11-05 [low, F, DELETE] Orphan doc comments left above other functions after deletions
- Where: `tests/journeys/tests/common/mod.rs::service_account_can`; `tests/journeys/tests/common/mod.rs::identity_pods`
- What: The doc comments of deleted helpers remain as the first line of other functions' docs, so both functions are documented as doing something they do not do.
- Quote `tests/journeys/tests/common/mod.rs`: `/// Run a pod command such as 'SHOW CONFIG' (C9), returning stdout on success.`
- Quote `tests/journeys/tests/common/mod.rs`: `/// Run a command and return its standard output.`
- Action: Delete the two stale lines.

### R11-06 [low, F, RESTRUCTURE] Single-crate helpers kept in the shared test crate
- Where: `test-support/infrastructure/collector.rs::deployed_collector`; `test-support/infrastructure/fixture_digest.rs::fixture_artifact_digest`; `test-support/infrastructure/operations.rs::package_version`; `test-support/infrastructure/publish.rs::Server::request_methods`
- What: CLAUDE.md: a helper for a single crate belongs in that crate's tests/common/. collector is used only by xtask/tests/otel_collector.rs, which the branch moved into xtask. fixture_digest is used only by crates/env. operations is used only by crates/release, and its pub package_version is used only by sealed in the same file. The branch added request_methods, which only crates/release uses.
- Quote `test-support/infrastructure/collector.rs`: `pub fn deployed_collector() -> anyhow::Result<Vec<Value>> {`
- Quote `test-support/infrastructure/fixture_digest.rs`: `pub fn fixture_artifact_digest(root: &Path) -> anyhow::Result<wamn_digest::Digest> {`
- Action: Move collector into xtask/tests, fixture_digest into crates/env/tests/common, and operations into the crates/release test module. Make package_version private.

### R11-07 [low, F, DOC] Stand-in comment says no chart attribute is dropped, but disablePassword is
- Where: `test-support/infrastructure/database.rs::ManagedRole`; `test-support/infrastructure/database.rs::managed_role_sql`
- What: The branch renamed the field to _disable_password and ignores it, and managed_role_sql gives every login role a password. Charts set disablePassword: true for wamn_identity_issuer_login and every project login. So grant tests log in by password as roles that production admits only by certificate. The comment hides this.
- Quote `test-support/infrastructure/database.rs`: `/// stand-in never drops an attribute that the chart declares.`
- Quote `test-support/infrastructure/database.rs`: `    _disable_password: bool,`
- Action: Correct the comment: the stand-in gives each login the shared test password, including disablePassword roles, because it has no client certificates.

### R11-08 [low, F, EDIT] Test-side Helm calls without a deadline
- Where: `tests/journeys/tests/smoke.rs::latest_trust_release_records`; `test-support/infrastructure/helm.rs::template`
- What: smoke.rs runs helm get all once for each deployed release with no timeout, while every other journey command runs under COMMAND_DEADLINE. The shared helm::template runs helm show chart and helm template with a blocking std::process call and no limit. A hung API server or helm process holds the test until the harness is killed.
- Quote `tests/journeys/tests/smoke.rs`: `            .output()`
- Quote `test-support/infrastructure/helm.rs`: `    let output = child.wait_with_output()?;`
- Action: Run the smoke helm call through common::run or a tokio timeout. Give helm::template a bounded wait.

### R11-09 [low, F, EDIT] V1 and V2 names kept in rewritten test inputs
- Where: `xtask/src/prepare_tests.rs::run`; `tests/journeys/tests/lifecycle.rs`; `docs/operations/running-tests.md`
- What: The branch rewrote the prepare-tests export list but kept WAMN_ROLLBACK_FIXTURE_V1_SOURCE and _V2_SOURCE. The naming ruling bars V2 names.
- Quote `xtask/src/prepare_tests.rs`: `        ("WAMN_ROLLBACK_FIXTURE_V2_SOURCE", healthy_rollout),`
- Action: Rename them to WAMN_ROLLBACK_FIXTURE_SOURCE and WAMN_ROLLBACK_FIXTURE_NEXT_SOURCE in the three files.

### R11-10 [low, F, RESTRUCTURE] Journey crate directory breaks the directory-name rule
- Where: `tests/journeys/Cargo.toml`
- What: docs/structure.md says that a directory name equals the crate name without the wamn- prefix. The crate wamn-journey-tests lives in tests/journeys. Every other workspace member follows the rule. The branch restructured this crate (support moved, tests/common/cluster added) but kept the name.
- Quote `tests/journeys/Cargo.toml`: `name = "wamn-journey-tests"`
- Action: Rename the directory to tests/journey-tests, or rename the crate to wamn-journeys. Update the #[path] includes in xtask/src/lib.rs and the docs.

### R2-06 [low, F, DELETE] Wait::Provision equals Wait::None except that it removes the process deadline
- Where: `crates/kubernetes/src/helm.rs::Wait::Provision`; `crates/kubernetes/src/helm.rs::mutation_output`
- What: The new Provision variant produces the same Helm arguments and timeout as None; its only effect is to drop the Rust deadline on the Helm process for org and env provisioning and their recovery. That adds a variant and leaves a network-bound child process with no deadline, against the rule that every wait has one.
- Quote `crates/kubernetes/src/helm.rs`: `        Wait::None | Wait::Provision => {}`
- Quote `crates/kubernetes/src/helm.rs`: `        Wait::Provision | Wait::Platform { .. } => None,`
- Action: Delete Wait::Provision and use Wait::None at its four call sites so the process keeps the phase-plus-grace deadline.

### R2-07 [low, F, DELETE] kubernetes-client ErrorType and Error.type_ are only written, never read
- Where: `crates/kubernetes-client/src/lib.rs::ErrorType`; `crates/kubernetes-client/src/lib.rs::Error::type_`; `crates/kubernetes-client/src/client.rs::cluster_config`
- What: The branch deleted the only reader (control's credential store checked NoCluster) and the other variant. Now cluster_config sets type_ = Some(NoCluster) and no code anywhere reads type_ or names ErrorType.
- Quote `crates/kubernetes-client/src/lib.rs`: `    pub type_: Option<ErrorType>,`
- Quote `crates/kubernetes-client/src/client.rs`: `        error.type_ = Some(ErrorType::NoCluster);`
- Action: Delete ErrorType, the type_ field and the assignment in cluster_config.

### R2-08 [low, F, DELETE] APPLY_MANAGER is dead after the branch removed every server-side apply from Rust
- Where: `crates/kubernetes-client/src/client.rs::APPLY_MANAGER`
- What: All users (deployment_components, env_resources, org_resources) were deleted by the branch; git grep finds only the definition.
- Quote `crates/kubernetes-client/src/client.rs`: `pub const APPLY_MANAGER: &str = "wamn";`
- Action: Delete the constant.

### R2-09 [low, F, DELETE] apply_grants_sql is re-exported only for an integration test
- Where: `crates/platform-install/src/lib.rs::apply_grants_sql`; `crates/platform-install/tests/platform_event_live.rs::a_platform_command_keeps_two_immutable_events`
- What: The branch added a crate-root pub use of the private apply module; its only user outside the crate is the new live test. The rule forbids public items that exist only for tests. system_schema_sql and the pub sql module also have no user outside the crate.
- Quote `crates/platform-install/src/lib.rs`: `pub use apply::apply_grants_sql;`
- Quote `crates/platform-install/tests/platform_event_live.rs`: `        wamn_platform_install::apply_grants_sql(),`
- Action: Make apply_grants_sql pub(crate) and let the test reach the grants through provision_system::install_system or the test bootstrap helper; make system_schema_sql and the sql module crate-private.

### R2-10 [low, F, EDIT] namespace_exists calls the API with no request deadline
- Where: `crates/kubernetes/src/org_resources.rs::namespace_exists`
- What: The branch added this GET for org install recovery without the REQUEST_TIMEOUT wrapper that the rest of the crate uses, so it relies only on the client's transport timeouts.
- Quote `crates/kubernetes/src/org_resources.rs`: `    let namespace = namespaces.get_opt(name).await?;`
- Action: Wrap the call in tokio::time::timeout(REQUEST_TIMEOUT, ...).

### R2-11 [low, F, TEST] Org Job test now compares job::manifest output with itself
- Where: `crates/platform-install/src/org_install.rs::tests::org_jobs_use_the_wamn_job_security_contexts_and_resources`
- What: org_job now builds from job::manifest, and the edited test asserts the security context and resources equal those of job::manifest. The check cannot fail unless org_job overwrites those fields, and it tests static generated output.
- Quote `crates/platform-install/src/org_install.rs`: `    let mut manifest = job::manifest(account, image, &[], args);`
- Quote `crates/platform-install/src/org_install.rs`: `        let operation_job = job::manifest("op-example", image, &[], &[]);`
- Action: Delete the test.

### R2-12 [low, F, TEST] Rollback route test still checks a removed annotation format
- Where: `crates/kubernetes/src/helm.rs::tests::an_app_rollback_requires_its_service_to_carry_the_route`
- What: The branch edited this test but kept the 'legacy' case with the removed host-based annotation. That case only repeats serde deny_unknown_fields on ReleaseAnnotation and tests a removed feature.
- Quote `crates/kubernetes/src/helm.rs`: `        let legacy = service(&json!({"host":"shop--acme.example.test","digest":digest}));`
- Action: Delete the legacy case; keep the old-shape and mounted cases.

### R2-13 [low, F, DOC] publish_login comment names the operator as the Secret owner
- Where: `crates/kubernetes/src/env_resources.rs::publish_login`
- What: After the branch, the org and env-boundary charts create the Secret and the SQL Job writes its data; the doc comment says the operator prepared it.
- Quote `crates/kubernetes/src/env_resources.rs`: `/// Publish both keys together to the Secret the operator prepared for the Job.`
- Action: Say that the chart creates the Secret and the SQL Job writes the login and password.

### R3-04 [low, F, DELETE] require_connected and deployment::exists are dead
- Where: `crates/env/src/env_registry.rs::require_connected`; `crates/env/src/registry/deployment.rs::exists`
- What: The only caller of require_connected was platform_migrations.rs, which the branch deleted. deployment::exists is called only by require_connected. git grep finds no other use.
- Quote `crates/env/src/env_registry.rs`: `pub async fn require_connected(`
- Quote `crates/env/src/registry/deployment.rs`: `pub async fn exists(`
- Action: Delete both functions.

### R3-05 [low, F, DELETE] Unreachable schema-mode fallback disagrees with the registry rule
- Where: `crates/env/src/env/document/plan.rs::EnvDocument::schema_mode`; `crates/env/src/env/document.rs::tests::omitted_schema_mode_defaults_to_migrate`; `crates/env/src/registry/configuration.rs::write`
- What: The registry resolves an omitted mode from env.disposable (reset or migrate). schema_mode() falls back to Migrate instead. Its only product caller (sql::schema::plan) gets the document from registry::configuration::read, which requires schema_mode IS NOT NULL, so the fallback is never used. A unit test still checks the second, different rule.
- Quote `crates/env/src/env/document/plan.rs`: `self.settings.schema.mode.unwrap_or(SchemaMode::Migrate)`
- Quote `crates/env/src/registry/configuration.rs`: `(SELECT CASE WHEN e.disposable THEN 'reset' ELSE 'migrate' END \`
- Action: Have the diff use the stored mode (expect it, or carry SchemaMode in the read document). Delete the fallback and the omitted_schema_mode_defaults_to_migrate test.

### R3-06 [low, F, RESTRUCTURE] Host upgrade split into prepare plus boxed future with one caller
- Where: `crates/env/src/env/release.rs::prepare_host_upgrade`; `crates/env/src/env/release.rs::Upgrade`; `crates/env/src/env/ensure.rs::upgrade_host`
- What: prepare_host_upgrade returns a Pin<Box<dyn Future>> so recovery and upgrade can be separated, but its only caller awaits both at once (.await?.await). The type alias and the boxing serve no second use.
- Quote `crates/env/src/env/release.rs`: `pub(super) type Upgrade<'a> = Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send + 'a>>;`
- Action: Make one async fn that recovers and upgrades the host release. Delete the Upgrade alias.

### R3-07 [low, F, DELETE] Platform and DatabaseFiles keep duplicate handles
- Where: `crates/env/src/database_files.rs::DatabaseFiles`; `crates/env/src/env/mod.rs::Platform`; `crates/env/src/env/runtime.rs::resolve_platform`
- What: DatabaseFiles already wraps Arc<KubernetesApi> and has a hand-written Clone that nothing calls, and Platform wraps it in a second Arc. After resolve_platform, Platform.chart and Platform.selected_chart hold the same chart directory. release.rs reads one and operation.rs reads the other.
- Quote `crates/env/src/database_files.rs`: `impl Clone for DatabaseFiles {`
- Quote `crates/env/src/env/runtime.rs`: `chart.directory().clone_into(&mut platform.chart);`
- Action: Delete the Clone impl and the outer Arc (or the inner one). Read the chart directory only from selected_chart and drop the copy into Platform.chart.

### R3-08 [low, F, RESTRUCTURE] Retention lock SQL duplicates the package lock SQL
- Where: `crates/env/src/retention.rs::RETENTION_LOCK_SQL`; `crates/postgres/src/lib.rs::PACKAGE_LOCK_SQL`
- What: Both constants are the same generic statement that takes a transaction advisory lock for a text key. Two owners exist for one SQL object.
- Quote `crates/env/src/retention.rs`: `pub const RETENTION_LOCK_SQL: &str = "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))";`
- Quote `crates/postgres/src/lib.rs`: `pub const PACKAGE_LOCK_SQL: &str = "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))";`
- Action: Keep one key-parameterized lock statement in wamn-postgres (for example TEXT_LOCK_SQL) and use it in both places. Delete RETENTION_LOCK_SQL.

### R3-09 [low, F, EDIT] reset_database waits for the package lock with no deadline
- Where: `crates/env/src/env_sql_effects.rs::reset_database`
- What: The branch moved reset to the shared package lock key, but it still takes it with a blocking pg_advisory_xact_lock and no statement timeout. apply_package takes the same key with lock_session and a 10-minute deadline. Reset waits without a bound if a session keeps the key.
- Quote `crates/env/src/env_sql_effects.rs`: `sqlx::query(wamn_postgres::PACKAGE_LOCK_SQL)`
- Action: Take the lock with wamn_postgres::migrations::lock_session and a deadline, or SET LOCAL lock_timeout before the statement.

### R3-10 [low, F, DELETE] install_project return value and duplicate instance readers are unused complexity
- Where: `crates/env/src/project_setup.rs::install_project`; `crates/env/src/env_sql_effects.rs::capture_instance`; `crates/env/src/env_sql_effects.rs::instance`
- What: install_project returns whether it installed, and no caller reads the bool. capture_instance and instance both read the active instance suffix through registry::deployment::instance_suffix: one wraps it in a provisioning read transaction and one does not.
- Quote `crates/env/src/project_setup.rs`: `pub async fn install_project(client: &mut sqlx::PgConnection) -> anyhow::Result<bool> {`
- Action: Return () from install_project. Keep one instance reader and use it in capture_gap.rs and operation.rs.

### R4-05 [low, F, DELETE] SourceBuilder keeps a Result that is always Ok
- Where: `crates/build/src/source_build.rs::SourceBuilder`; `services/cli/src/dev/command.rs::run`; `services/cli/src/app_verbs.rs::deploy`
- What: Both callers now build `describe: Ok(...)` after `?`, so the stored anyhow::Result, its error remapping in build() and the custom Debug impl serve nothing.
- Quote `crates/build/src/source_build.rs`: `    pub describe: anyhow::Result<DescribeMode<'a>>,`
- Action: Make the field DescribeMode<'a>, derive Debug, and drop the map_err in SourceBuilder::build.

### R4-06 [low, F, DELETE] publish_from_env takes a document only to return an unused app
- Where: `crates/build/src/source_deploy.rs::publish_from_env`; `services/cli/src/app_verbs.rs::deploy`
- What: sources() no longer reads the environment document, so publish_from_env uses it only for selected_app. Its only caller drops that AppName (`published.1`) and has already selected the app with into_app and select_app.
- Quote `crates/build/src/source_deploy.rs`: `    let app = selected_app(document)?.clone();`
- Quote `services/cli/src/app_verbs.rs`: `            published.1`
- Action: Drop the document parameter and return only the Digest; drop the select_app call in app_verbs::deploy if nothing else needs it.

### R4-07 [low, F, RESTRUCTURE] AUTHORED_MANIFEST constant beside a wamn.k literal
- Where: `crates/build-output/src/lib.rs::AUTHORED_MANIFEST`; `crates/codegen/src/kcl.rs (outside scope)`
- What: The new build-output crate owns the authored manifest name, but the only product reader of wamn.k still spells the literal; AUTHORED_MANIFEST is used by is_authored and a codegen test only. Two owners for one file name.
- Quote `crates/build-output/src/lib.rs`: `pub const AUTHORED_MANIFEST: &str = "wamn.k";`
- Quote `crates/codegen/src/kcl.rs`: `    run_kcl(&module, directory, Path::new("wamn.k"))`
- Action: Use wamn_build_output::AUTHORED_MANIFEST in codegen/src/kcl.rs.

### R4-08 [low, F, DELETE] Unused files in the edited observer fixture
- Where: `crates/release/tests/fixtures/observer_package/component.json.in`; `crates/release/tests/fixtures/observer_package/workflow-graph.json`
- What: The branch edited this fixture's generated/wamn.json, but no file in the repository reads component.json.in or workflow-graph.json (only generated/wamn.json is read, by component_admission tests).
- Quote `crates/release/src/component_admission.rs`: `            "../tests/fixtures/observer_package/generated/wamn.json"`
- Action: Delete the two files.

### R5-04 [low, F, DELETE] EventBroker policy struct and validate_inputs check only constants
- Where: `crates/broker/src/deployment.rs::EventBroker`; `crates/broker/src/streams.rs::validate_inputs`
- What: The branch moved EventBroker into the broker crate with a Default, and the only caller passes EventBroker::default(), so the replica and window checks test fixed values. The org and project token check repeats the slug rule that OrgId and ProjectId already enforce at parse. This is a config struct and a validator that cannot fail.
- Quote `crates/env/src/env/ensure.rs`: `        &wamn_broker::deployment::EventBroker::default(),`
- Quote `crates/broker/src/streams.rs`: `        (1..=5).contains(&replicas),`
- Action: Replace EventBroker with two private constants (replicas 1, duplicate window 120 s) used by source_stream_config. Delete validate_inputs and the policy parameter of provision.

### R5-05 [low, F, TEST] CDC reader batch publishing, Begin/Commit position check and late causation have no test
- Where: `crates/event/src/reader.rs::publish_rows`; `crates/event/src/reader.rs::drain_frames`
- What: Rows are now sent as they arrive and settled every MAX_IN_FLIGHT rows before Commit. A Begin/Commit position mismatch now reopens the session, and a causation message that arrives after the first row is now dropped (before, it was applied to every row). The only drain test uses two rows and none of these paths. A dropped stamp removes the depth-16 loop bound for that transaction; this is safe only while the plugin emits the stamp at begin (crates/plugin/src/operation_sql/mod.rs).
- Quote `crates/event/src/reader.rs`: `                                "ignored late or repeated wamn.causation"`
- Quote `crates/event/src/reader.rs`: `        state.messages.len() == MAX_IN_FLIGHT`
- Action: Extend the existing Input/Publisher unit test: a transaction of MAX_IN_FLIGHT+1 rows with an ack failure in the second batch, a mismatched Commit position, and a causation frame after a row.

### R5-06 [low, F, EDIT] Publish stall time counts from the first row of the transaction
- Where: `crates/event/src/reader.rs::publish_rows`
- What: Rows now publish as PostgreSQL streams them, but first_attempt is set at the first send of the transaction and never resets after a settled batch. In a transaction that takes longer than stall_threshold to stream, the first transient ack failure logs CDC_PUBLISH_STALLED at once, a false alert.
- Quote `crates/event/src/reader.rs`: `    let first_attempt = *state.first_attempt.get_or_insert_with(Instant::now);`
- Action: Set first_attempt at the first failed send or settle, and clear it when a batch settles.

### R5-07 [low, F, DELETE] Condition cache key carries a redundant version
- Where: `crates/event/src/matching.rs::CompiledCondition`; `crates/plugin/src/workflow/admission.rs::condition`
- What: The cache hit requires both version equality and compiled.expression.as_str() == source. The source text alone decides the compiled expression, so the version, and the extra column the host reads to supply it, add nothing.
- Quote `crates/event/src/matching.rs`: `            compiled.version == version && compiled.expression.as_str() == source`
- Action: Key the cache on workflow and compare the source only. Pass Option<&str> and stop reading version in the admission row.

### R6-03 [low, F, RESTRUCTURE] Route authenticator holds the same Authorization twice
- Where: `crates/authentication/src/route_authentication.rs::PlatformRouteAuthenticator`; `services/host/src/host.rs::run (outside scope)`
- What: The branch changed connection_cache from a trait object to Option<Arc<Authorization>>, the same type as the postgres field, and the only product caller passes the same Arc. The Option only adds a path where signature and connection-PAT routes return 503 when the builder call is forgotten.
- Quote `crates/authentication/src/route_authentication.rs`: `    connection_cache: Option<Arc<Authorization>>,`
- Quote `services/host/src/host.rs`: `            .with_connection_cache(authorization),`
- Action: Delete connection_cache and with_connection_cache; connection_facts calls Arc::clone(&self.postgres).project_facts(project).

### R6-04 [low, F, RESTRUCTURE] Login switch code is copied three times and the branch patched each copy
- Where: `crates/identity/src/platform_login.rs::platform_connection`; `crates/postgres/src/database.rs::capture_configuration (outside scope)`; `crates/postgres/src/migration_scope.rs::project_configuration (outside scope)`
- What: Three functions set username, derive credentials.name with project_login_certificate and now also copy it to server_ca.name; the branch added the server_ca line to each copy. A future change to the login certificate rule must again be made three times.
- Quote `crates/identity/src/platform_login.rs`: `    config.server_ca.name.clone_from(&config.credentials.name);`
- Quote `crates/postgres/src/database.rs`: `    config.server_ca.name.clone_from(&config.credentials.name);`
- Action: Add one ConnectionConfig::with_login(login) in wamn-postgres and call it from the three places; delete crates/identity/src/platform_login.rs and call it from control directly.

### R6-06 [low, F, DELETE] Principal keeps a type nothing reads
- Where: `crates/identity/src/principal.rs::Principal`; `crates/identity/src/principal.rs::PrincipalType`; `crates/identity/src/identity.rs::disable_principal`
- What: After the branch removed principal_type(), no code reads Principal.type_; PrincipalType::as_str and Display are used only by its own test. disable_principal still RETURNs and decodes id and type, and its only caller discards the result.
- Quote `crates/identity/src/principal.rs`: `    type_: PrincipalType,`
- Quote `crates/identity/src/identity/org.rs`: `    super::disable_principal(tx, principal).await?;`
- Action: Reduce Principal to the id (or use PrincipalId directly), delete PrincipalType, and make disable_principal return ().

### R6-07 [low, F, RESTRUCTURE] identity_issuer_login validates the issuer and returns a constant
- Where: `crates/identity-protocol/src/issuer.rs::identity_issuer_login`; `services/identity-service/src/lib.rs::IdentityConfig::new`
- What: The new portable function ignores the issuer except to validate it and always returns wamn_role::IDENTITY_ISSUER_LOGIN, so its name and signature suggest a per-issuer login that does not exist. It is the reason identity-protocol gained the url dependency, and its only product caller is IdentityConfig::new.
- Quote `crates/identity-protocol/src/issuer.rs`: `pub fn identity_issuer_login(issuer: &str) -> Result<LoginName, InvalidIssuer> {`
- Action: Compare username with IDENTITY_ISSUER_LOGIN directly in IdentityConfig::new and move the issuer check there; delete identity_issuer_login, InvalidIssuer and the url dependency.

### R6-08 [low, F, RESTRUCTURE] NATS limits refusal decoded twice; its wire code is a sentence
- Where: `crates/identity-client/src/nats.rs::post`; `crates/identity-protocol/src/wire.rs::IdentityRefusalCode`
- What: post decodes RefusalBody<String>, then decodes the string again with StrDeserializer into IdentityRefusalCode, and returns the wire string as the error text. NatsLimitsConflict is serialized as a prose sentence while the other codes are snake_case identifiers.
- Quote `crates/identity-client/src/nats.rs`: `            let code = IdentityRefusalCode::deserialize(StrDeserializer::<ValueError>::new(&error));`
- Quote `crates/identity-protocol/src/wire.rs`: `    #[serde(rename = "NATS environment limits conflict with usage or store capacity")]`
- Action: Rename the code to nats_limits_conflict, decode serde_json::from_slice::<RefusalBody>(&body) once, and give the client its own fixed error message.

### R6-09 [low, F, DELETE] access_token_verifier is public but has one in-module caller
- Where: `crates/authentication/src/access_token.rs::access_token_verifier`
- What: The branch added a public general constructor taking a JWKS URL, audience and algorithm list, but the only caller is org_access_token_verifier in the same module; host and control call org_access_token_verifier.
- Quote `crates/authentication/src/access_token.rs`: `pub fn access_token_verifier(`
- Action: Fold access_token_verifier into org_access_token_verifier.

### R6-10 [low, F, RESTRUCTURE] Identity clients take a token path that every product caller sets to the constant
- Where: `crates/identity-client/src/users.rs::UserClient::new`; `crates/identity-client/src/nats.rs::NatsClient::new`
- What: The branch replaced the pub(super) test constructor with_token_file by a token parameter on the public new; control and the env worker always pass TOKEN_PATH, and only the identity-client unit test passes another path. The test seam moved into the public API, while host_user_credentials in the same crate hard-codes TOKEN_PATH.
- Quote `services/control/src/lib.rs`: `        identity: UserClient::new(&config.identity_issuer, identity_ca, Path::new(TOKEN_PATH))?,`
- Quote `crates/env/src/env/broker.rs`: `    NatsClient::new(issuer, Path::new(IDENTITY_CA), Path::new(TOKEN_PATH))`
- Action: Read TOKEN_PATH inside new and let the unit test exercise IdentityHttp directly with its fixture token file.

### R6-11 [low, F, RESTRUCTURE] Three unix_seconds functions for one clock read
- Where: `crates/identity/src/session_token.rs::unix_seconds`; `crates/identity/src/session_exchange.rs::unix_seconds`; `crates/identity/src/nats.rs::unix_seconds`
- What: The branch added UnixTimeError and turned two functions into wrappers that only remap that error, so the crate has three public or crate-public entry points for the same value.
- Quote `crates/identity/src/session_exchange.rs`: `    crate::session_token::unix_seconds().ok()`
- Quote `crates/identity/src/nats.rs`: `    session_token::unix_seconds().map_err(|error| match error {`
- Action: Keep one unix_seconds in session_token returning an error type both callers map at the call site; delete the two wrappers and UnixTimeError's variant mapping.

### R6-12 [low, F, DOC] History and issue ids kept in a touched module doc
- Where: `crates/identity-protocol/src/authority_class.rs`
- What: One changed file in scope keeps issue ids and ruling history in its module doc (3 lines). The ALL doc says it is for table-driven tests, but wamn-postgres and wamn-env use it in product code.
- Quote `crates/identity-protocol/src/authority_class.rs`: `//! 'wamn-0h0g.22.14' ruled this vocabulary closed and total: one role family per`
- Action: State only the current rule (closed set, no parser) and fix the ALL doc.

### R6-13 [low, I, EDIT] Project list returns a boolean as text
- Where: `crates/identity/src/identity/control.rs::ORG_PROJECTS_SQL`; `crates/identity-protocol/src/records.rs::ProjectSummary`
- What: The moved SQL maps registry.project.active to 'active' or 'inactive' text, and ProjectSummary.state is a String, while project_envs in the same crate returns the boolean. One fact has two wire forms.
- Quote `crates/identity-protocol/src/records.rs`: `    pub state: String,`
- Action: Return active: bool in ProjectSummary and select p.active.

### R7-02 [low, F, TEST] Blobstore store and file tests need docker and helm to build a BoundContainer
- Where: `crates/blobstore/src/store.rs::tests`; `crates/blobstore/src/files.rs::tests`; `crates/blobstore/tests/common/connection.rs::ActiveConnection`
- What: Removing ConnectionAuthority::Test leaves a live ConnectionFacts read as the only way to build a BoundContainer, so 20 tests of pure object logic (prefix stripping in list, traversal refusal, staging repair, upload deadline, read-binding refusals) moved to #[ignore = "requires: docker, bin:helm"] and no longer run in the default cargo test. Their contracts do not need a database.
- Quote `crates/blobstore/src/store.rs`: `    #[ignore = "requires: docker, bin:helm"]`
- Quote `crates/blobstore/tests/common/connection.rs`: `    pub(crate) async fn start() -> anyhow::Result<Self> {`
- Action: Owner choice, see decision.
- Planner: Fix without a test-only constructor: split bind into the database read and a pure product constructor; tests call the constructor with an in-memory object store.

### R7-03 [low, F, RESTRUCTURE] Storage probe copies object_store's private default User-Agent with a pinned version
- Where: `crates/storage/src/client.rs::ProbeConnector::connect`
- What: ProbeConnector rebuilds the reqwest client by hand and hard-codes the upstream default User-Agent string with the version 0.14.2, which drifts silently on an object_store upgrade. It also copies only part of ClientOptions (no compression settings, no read or pool options).
- Quote `crates/storage/src/client.rs`: `            .user_agent(user_agent.as_deref().unwrap_or("object_store/0.14.2"));`
- Action: Set the User-Agent explicitly in the ClientOptions given to both builders, so the connector always finds a configured value, and delete the literal fallback.

### R7-04 [low, F, RESTRUCTURE] File routes repeat storage type and blobstore interface literals
- Where: `crates/plugin/src/blobstore/file_route.rs::FileRoutes::lookup`; `crates/plugin/src/blobstore/file_route.rs::declares_store`
- What: lookup re-checks integration_type against "gcs" | "s3", a fact wamn-connection-type owns and that ObjectStorage::bind already enforces through ConnectionDefinition::Blobstore. lookup and declares_store compare the interface with the literal "wasmcloud:blobstore", while blobstore/mod.rs in the same branch switched to ComponentConnectionType::Blobstore.import_package().
- Quote `crates/plugin/src/blobstore/file_route.rs`: `        if !matches!(generation.integration_type.as_str(), "gcs" | "s3") {`
- Quote `crates/plugin/src/blobstore/file_route.rs`: `            binding.interface == "wasmcloud:blobstore" && binding.selector.name() == Some(alias)`
- Action: Delete the integration_type check (open_files refuses a non-storage definition) and use ComponentConnectionType::Blobstore.import_package() for both interface comparisons.

### R7-05 [low, F, RESTRUCTURE] OperationHost carries a second Option of the same Authorization for tests
- Where: `crates/plugin/src/host.rs::OperationHost::new`; `crates/plugin/src/operation.rs::OperationHost::bind_entry_instance`
- What: After the ConnectionCache trait was replaced by the concrete type, connection_cache is Option<Arc<Authorization>> next to authorization: Arc<Authorization>. The only production caller passes Some of the same Arc; None comes only from two tests (session_identity/tests.rs, platform_http.rs tests). The Option is a test-only path in product code.
- Quote `crates/plugin/src/host.rs`: `    pub(super) connection_cache: Option<Arc<Authorization>>,`
- Quote `services/host/src/host.rs`: `        Some(Arc::clone(&authorization)),`
- Action: Delete the connection_cache field and parameter and use self.authorization in bind_entry_instance; update the two tests.

### R7-06 [low, F, RESTRUCTURE] Two per-workload lazy registries for one set of file routes
- Where: `services/host/src/host/files.rs::Files`; `crates/plugin/src/blobstore/result_signing.rs::OperationHost::file_routes`
- What: Files.apps (OnceCell<HostRouteDelivery>) in the host and OperationHost.file_workloads (OnceCell<FileRoutes>) in the plugin are keyed by the same workload id and registered together; unregister runs from both PlatformHttp and clear_component_identity. file_routes also builds its own ReleaseContext for an app that bind_entry_instance already built one for.
- Quote `services/host/src/host/files.rs`: `    apps: RwLock<HashMap<String, Arc<AppFiles>>>,`
- Quote `crates/plugin/src/host.rs`: `    pub(super) file_workloads: RwLock<HashMap<String, Arc<WorkloadFiles>>>,`
- Action: Keep one registry: let the host build HostRouteDelivery on each request from postgres.file_routes(workload), and delete Files.apps.

### R7-07 [low, F, DELETE] Host reads OCI CA paths from an environment variable no chart sets
- Where: `services/host/src/host.rs::run`
- What: The chart passes --oci-ca-path per path (runtime-operator deployment.yaml from env values ociCaPaths); no chart sets WAMN_OCI_CA_PATHS on host pods. The env fallback is a second input route to the host process that nothing uses.
- Quote `services/host/src/host.rs`: `        parse_registry_ca_paths(std::env::var_os(REGISTRY_CA_PATHS_ENV).as_deref())`
- Action: Delete the fallback and the REGISTRY_CA_PATHS_ENV import; use args.oci_ca_paths only.

### R7-08 [low, F, DELETE] Unused crate-root re-exports in wamn-engine
- Where: `crates/engine/src/lib.rs`
- What: The branch edited the root re-export list but kept DEFAULT_CORE_INSTANCES, build_engine_with_host_memory, host_memory_budgets and HostPlugin; every caller uses wamn_engine::engine::... or wash_runtime directly (git grep finds no root-path use). Duplicate public paths.
- Quote `crates/engine/src/lib.rs`: `pub use wash_runtime::plugin::HostPlugin;`
- Action: Reduce the root re-export to build_engine (used by component-admission, build tests and edge tests) and delete the other four.

### R7-09 [low, F, RESTRUCTURE] ConnectionAuthority is a one-variant enum with a hand-written Clone
- Where: `crates/blobstore/src/store.rs::ConnectionAuthority`; `crates/blobstore/src/store.rs::BoundContainer`
- What: After the Test variant was deleted, ConnectionAuthority has only Live, so every use destructures it irrefutably. The branch also replaced #[derive(Clone)] on BoundContainer with a manual impl that does exactly what derive does.
- Quote `crates/blobstore/src/store.rs`: `pub(super) enum ConnectionAuthority {`
- Quote `crates/blobstore/src/store.rs`: `impl Clone for BoundContainer {`
- Action: Make it a struct (facts, id, generation) and restore #[derive(Clone)].

### R7-10 [low, F, DOC] History and section references left in touched product comments
- Where: `services/host/src/host/app_route.rs::AppRoutes::permission_list`; `crates/engine/src/engine.rs::host_memory_budgets`
- What: 2 comments in 2 files the branch rewrote: a design-document section number (§4.6) and a history note (previously installed through a bespoke pooling configuration).
- Quote `services/host/src/host/app_route.rs`: `    /// role: whether the role holds it and whether a role can take it (§4.6).`
- Quote `crates/engine/src/engine.rs`: `/// values it previously installed through a bespoke pooling configuration.`
- Action: Drop the section reference and the history clause.

### R8-02 [low, F, TEST] Error classification enums exist only for tests
- Where: `crates/component-admission/src/lib.rs::ComponentAdmissionError::type_`; `crates/component-admission/src/lib.rs::ComponentAdmissionErrorType`; `crates/component-policy/src/component_facts.rs::ComponentFactErrorType`
- What: The branch deleted the error_type() accessors, so no production code reads the type_ field: component-admission needs expect(dead_code) outside tests, and ComponentFactError.type_ is read only by its PartialEq derive and tests. Two public enums (6 and 14 variants) now exist only so tests can assert which rule refused.
- Quote `crates/component-admission/src/lib.rs`: `        expect(dead_code, reason = "The type is part of the debug output.")`
- Quote `crates/component-policy/src/component_facts.rs`: `pub enum ComponentFactErrorType {`
- Action: Delete both type_ fields and enums, or give them a production reader.
- Planner: Fix: delete the type enums; tests assert on the error variants or messages.

### R8-03 [low, F, DELETE] host_route_package and host_route_version exported with no outside user
- Where: `crates/routes/src/host_route.rs::host_route_package`; `crates/routes/src/lib.rs`
- What: The branch removed the last outside caller (control execution/service.rs on main). host_route_package now only wraps wamn_package::CONTROL_PACKAGE_ID, a second name for one constant; both functions are still re-exported publicly.
- Quote `crates/routes/src/host_route.rs`: `pub const fn host_route_package() -> &'static str {`
- Quote `crates/routes/src/lib.rs`: `    host_operations, host_route_package, host_route_path_prefix, host_route_version,`
- Action: Drop both from the pub use; delete host_route_package and use PACKAGE/CONTROL_PACKAGE_ID inside host_route.rs.

### R8-04 [low, F, RESTRUCTURE] route_definition takes the auth policy twice
- Where: `crates/routes/src/http_route_data/mod.rs::route_definition`; `crates/engine/src/app.rs (outside scope)`
- What: The moved route_definition takes the raw policy JSON and its parsed AttachmentAuthPolicy from the caller; callers parse first, RouteDefinition stores the raw Value, and the engine parses it again at bind. One fact is carried in two forms and parsed in three places.
- Quote `crates/routes/src/http_route_data/mod.rs`: `    parsed_policy: &AttachmentAuthPolicy,`
- Quote `crates/engine/src/app.rs`: `                parse_attachment_auth_policy(&definition.auth_policy).with_context(|| {`
- Action: Pass only the raw policy and parse it once inside route_definition (refuse on failure), or store the typed policy in RouteDefinition.

### R8-05 [low, F, RESTRUCTURE] http_route_data uses a double #[path] indirection
- Where: `crates/routes/src/lib.rs::http_route_data`; `crates/routes/src/http_route_data/mod.rs::wire`
- What: Both http_route_data.rs and http_route_data/mod.rs exist; lib.rs points the module at mod.rs with #[path], and mod.rs includes ../http_route_data.rs as a private wire module and re-exports it. The layout exists only to avoid the file-name ambiguity the branch created.
- Quote `crates/routes/src/lib.rs`: `#[path = "http_route_data/mod.rs"]`
- Quote `crates/routes/src/http_route_data/mod.rs`: `#[path = "../http_route_data.rs"]`
- Action: Merge the wire types and route_definition into crates/routes/src/http_route_data.rs and delete the directory and both #[path] attributes.

### R8-06 [low, F, EDIT] Redundant clause in the app operation import check
- Where: `crates/component-policy/src/component_facts.rs::refuse_app_operation_imports`
- What: is_app_operation_import(x) is !(platform_family || is_registered_package(x)), so it implies !is_registered_package(x); the OR reduces to !is_registered_package. The first call does nothing and makes the rule read as two rules.
- Quote `crates/component-policy/src/component_facts.rs`: `            crate::is_app_operation_import(import) || !crate::is_registered_package(import)`
- Action: Filter with !crate::is_registered_package(import) only.

### R8-07 [low, F, TEST] validate_credential has no unit test
- Where: `crates/http/src/lib.rs::validate_credential`
- What: New pure function that decides whether control writes a connection: it refuses bad OAuth token URLs, JWT keys that cannot sign, AWS header fields and malformed credentials. No test in crates/http calls it, and no control test drives its refusals.
- Quote `crates/http/src/lib.rs`: `pub fn validate_credential(`
- Action: Add one unit test in crates/http that checks Parameters vs Credential refusals for each auth type.

### R8-08 [low, F, TEST] S3 endpoint origin rule is untested
- Where: `crates/connection-type/src/lib.rs::BlobstoreDefinition::parse_for`
- What: The branch now refuses an S3 endpoint that has a path, query, fragment or credentials, or is not http(s). The only test covers an absent or empty endpoint, so the new refusal has no test at the lowest tier.
- Quote `crates/connection-type/src/lib.rs`: `                        "S3 endpoint must be an HTTP origin without a path, query, or credentials",`
- Action: Extend blobstore_cdn_host_is_optional_and_accepts_only_an_http_origin to run the same origin cases against the S3 endpoint.

### R9-04 [low, I, EDIT] NetSuite transport failures answer internal_error, not retry
- Where: `apps/netsuite/component/src/operations.rs::export_request`
- What: The macro maps every ConnectionError other than CredentialUnavailable and Timeout, including Transport, to InternalError, although each contract has a retry case and http-common.rs classifies Transport as retryable. A dropped connection to NetSuite then reaches the caller as a non-retryable internal error.
- Quote `apps/netsuite/component/src/operations.rs`: `                                ErrorType::Connection(_) | ErrorType::InvalidResponse => {`
- Action: Map ConnectionError::Transport to the contract's Retry case, as classify_connection_error does.

### R9-05 [low, F, DELETE] wit/wasi-config has no user after the ingress change
- Where: `wit/wasi-config/package.wit`; `apps/guests/ingress/src/bindings.rs`
- What: The branch removed the wasi:config import and the ../../../wit/wasi-config bindgen path from the ingress guest, which was the only reader. git grep finds no bindgen path, world or include that names wit/wasi-config now; only crates/build hashes the whole wit directory.
- Quote `wit/wasi-config/package.wit`: `package wasi:config@0.2.0-rc.1;`
- Action: Delete wit/wasi-config.

### R9-06 [low, F, DELETE] Stale describe caches left in deleted packages
- Where: `apps/modbus_reader/.wamn/describe/v2.json`; `apps/edge_samples/.wamn/describe/v2.json (outside scope)`
- What: R-02 deleted the modbus_reader package (wamn.k and component), but its describe cache remains as the only file under apps/modbus_reader, under the old name v2.json; codegen now reads only describe.json. The same is true of apps/edge_samples.
- Quote `crates/codegen/src/describe_cache.rs`: `const FILE: &str = "describe.json";`
- Action: Delete apps/modbus_reader and apps/edge_samples directories.

### R9-07 [low, F, TEST] New ingress page-limit parsing has no test
- Where: `apps/guests/ingress/src/entry.rs::accepts_page_limit`; `apps/guests/ingress/src/tests.rs`
- What: The branch added null and decimal-string page-limit checks (no leading zero, nullable) to the ingress read validation. entry.rs compiles only for wasm32 and the native tests set read_limits to None, so no test reaches the new rules.
- Quote `apps/guests/ingress/src/entry.rs`: `        PageLimitType::DecimalString => value.as_str().and_then(|text| {`
- Quote `apps/guests/ingress/src/tests.rs`: `        read_limits: None,`
- Action: Move validate_read_limits and accepts_page_limit to lib.rs (no bindings needed) and add one unit test with integer, decimal-string, null and leading-zero limits.

### R9-08 [low, F, TEST] Numeric cursor keys accept NaN and Infinity untested
- Where: `apps/crates/guest/src/data_access/cursor.rs::numeric_key`
- What: The branch lets numeric sort keys NaN, Infinity and -Infinity round-trip through cursors. No test in apps/crates/guest or crates/scalar names these values.
- Quote `apps/crates/guest/src/data_access/cursor.rs`: `        "NaN" | "Infinity" | "-Infinity" => Some(value.to_owned()),`
- Action: Add the three values to the cursor round-trip unit test in cursor/id.rs.

### R9-09 [low, I, EDIT] Validation-to-generation expects remain (K10 in part)
- Where: `crates/codegen/src/generate/authored_feed.rs`; `crates/codegen/src/generate/operations.rs`; `crates/codegen/src/generate/publication.rs`; `crates/codegen/src/feed.rs`
- What: K10/A2-02 cut the expect("validated ...") links from 42 to 20 (authored_feed.rs 9, operations.rs 5, publication.rs 3, feed.rs, data.rs, component.rs 1 each). A disagreement between validation and an emitter still panics the build instead of refusing the manifest.
- Quote `crates/codegen/src/feed.rs`: `        let table = find_table(catalog, &from.schema, &from.table).expect("validated feed table");`
- Action: Pass the resolved feed table, statement and list from validation into the emitters, or return GenerateError at these sites.

### R9-10 [low, F, DELETE] codegen publication module only re-exports two constants
- Where: `crates/codegen/src/publication.rs`
- What: After A1-03 made it private, the module holds one line that re-exports ATTACHMENTS and COMPONENTS from generate::publication, and build.rs is its only user.
- Quote `crates/codegen/src/publication.rs`: `pub use crate::generate::publication::{ATTACHMENTS, COMPONENTS};`
- Action: Delete publication.rs and its mod line; import the constants from crate::generate::publication in build.rs.
