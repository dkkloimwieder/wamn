# Running tests

Run commands from the repository root unless a command changes directories.
[Testing strategy](../testing/strategy.md) defines what each test method establishes.
[Building](building.md) lists the toolchain and build prerequisites.

## Run the tests

Make sure that `WAMN_KCL` points to KCL or that `kcl` is on `PATH`. [KCL installation](building.md#package-manifests)
Run these commands in this order:

```bash
eval "$(cargo xtask prepare-tests)"
cargo test --workspace
cargo test --workspace --exclude wamn-journey-tests -- --ignored
```

Both test commands use `--workspace`, because a bare `cargo test` runs only the default members of the root workspace.
On an idle machine, the plain run takes about 60 s after the build. It is slower under load.
Run the third command on a machine with Docker.
The ignored run leaves out `wamn-journey-tests`, because all of its test targets need a cluster.
[Development on kind](#development-on-kind) gives the cluster run.

`cargo xtask prepare-tests` builds the test inputs once, before the run.
It builds every application under `packages/` that has a `wamn.k` file.
It builds each base before its overlays, with the committed SQL describe evidence and no database.
For the rollback and installed-digest variants, set `DATABASE_URL` to a superuser URL for the [pinned PostgreSQL version](../../deploy/charts/infrastructure/postgres-image).
The package build creates a temporary database and generates SQL describe evidence and history migrations for these variants.
The regular application builds write to `packages/target/wamn/<package>`.
It also builds the `workflow-service` and `ingress` guests from `packages/guests`.

The command then prints one `export` line for each prepared input.
`eval` sets these variables in the current shell:

| Variable | Prepared input |
| --- | --- |
| `WAMN_INGRESS_COMPONENT` | The release build of the `ingress` guest |
| `WAMN_WORKFLOW_SERVICE_COMPONENT` | The release build of the `workflow-service` guest |
| `WAMN_ROLLBACK_FIXTURE_SOURCE` | The original platform fixture source |
| `WAMN_ROLLBACK_FIXTURE_NEXT_SOURCE` | The next healthy release of the platform fixture |
| `WAMN_ROLLBACK_FIXTURE_FAILED_SOURCE` | The platform fixture release that cannot link on the host |
| `WAMN_INSTALLED_DIGEST_A_SOURCE` | The platform fixture with the installed-digest version |
| `WAMN_INSTALLED_DIGEST_B_SOURCE` | The same package and version with one more published table |

A test whose prepared input is missing fails. It does not skip.
After a source change to an application or either guest, run `prepare-tests` again.

The packages workspace is a separate Cargo workspace.
Run its tests per package, with the commands that [test-changes](#select-the-tests-for-a-change) prints.

### Apps workspace Clippy

Run `prepare-tests` first, because the packages workspace compiles the generated application code.
Then run Clippy on the packages workspace:

```bash
cargo clippy --manifest-path packages/Cargo.toml --locked --workspace --all-targets -- -D warnings
```

`cargo xtask repo-lint run` runs this command and the other Clippy variants of both workspaces.
It also runs formatting, `cargo deny check bans`, and the environment schema check.
It runs `cargo xtask machete` to check both workspaces for unused dependencies.
`cargo xtask repo-lint dry-run` prints each command and runs none.

## Select the tests for a change

```bash
cargo xtask test-changes --base main
```

The command compares the working tree with `--base`. It prints commands and runs no test.
The change set holds four groups of files:

- the files that the commits since the merge base with `--base` change, including deleted files
- the staged files
- the unstaged files
- the untracked files that Git does not ignore

Markdown files directly in the repository root and paths under the root directories `docs/` and `.beads/` select nothing.
If no other paths remain, the command prints nothing.

The command reads the Cargo metadata of both workspaces, `Cargo.toml` and `packages/Cargo.toml`.
The owner of a file is the package with the deepest directory that holds the file.
A changed file selects its owner.
A selected package also selects its normal and build dependents, transitively.
Then each package with a development dependency on a selected package is also selected.
Dependents count across both workspaces.
Selecting the device guest or `xtask` also selects `wamn-edge` because its tests load the prepared bundle. Changes to `wamn-release` select `xtask` through Cargo.

A change to a `Cargo.toml` or a `Cargo.lock` selects every package of its workspace.
Any other file that no package owns selects every package in both workspaces.

The command prints five tab-separated fields. It prints one line for most selected packages.

1. the workspace manifest
2. the package name
3. the reason, which names the changed file or the dependency that selected the package
4. the test command, `cargo test --manifest-path <manifest> -p <package>`
5. the same command with `-- --ignored`

Use the separate [kind procedure](#development-on-kind) for `wamn-journey-tests`.
For that package, the command prints a separate line for each journey target, with `rollout` first.
Cargo discovers the targets from `tests/journey-tests/tests`.
Run `prepare-tests` before the printed commands.

## Test-database isolation

No test connects to an interactive or shared database.
Each test that needs PostgreSQL, NATS, or RustFS starts its own container through `wamn-test-infrastructure`.
The test owns the returned value. Dropping the value removes the container.
There is no shared server, no lock, no `#[sqlx::test]` and no `DATABASE_URL` input.
Tests run in parallel, because each test has its own server.
Roles belong to the whole server, so a private server keeps the fixed product role names apart.

| Helper | Image | Returns |
| --- | --- | --- |
| `wamn_test_infrastructure::containers::start_postgres()` | `deploy/charts/infrastructure/postgres-image` | `Postgres` |
| `wamn_test_infrastructure::containers::start_nats(platform, operator_include)` | `nats.container.image.fullImageName` | `Nats` |
| `wamn_test_infrastructure::containers::start_object_store(bucket)` | `deploy/kind/object-store-image` | Container, loopback URL, and S3 credential |

At compile time, the helpers read the same image references as the charts and the kind cluster setup.
The NATS reference comes from `deploy/charts/platform/values.yaml`.

- NATS: `nats:2.15.4-alpine@sha256:0050e7ff21d17eb1930e244db2c8aa5e1e420920926ee66afbcd8b267add1243`
- RustFS: `rustfs/rustfs:1.0.7@sha256:69bd3c4d8d79b74723bfd68c9fbd9085155d4d4b44a5a136d87502f3075cc68c`

The single-server NATS fixture calls `render_platform_with` with clustering off.
This function supplies the fixed Rust values and runs `helm template`.
`start_nats` gives each container the rendered mounts, arguments and environment of the NATS server.
The operator Secret holds `operator_include`, the file that identity bootstrap returns.
The containers share a new self-signed certificate.
For a cluster, the fixture uses Docker DNS in place of the headless Service named in the NATS routes.
`Nats::connect_options()` requires TLS and trusts only the test certificate.
`crates/identity/tests/nats_isolation.rs` holds the NATS isolation tests. Each has the marker `requires: docker, bin:helm`.

The CloudNativePG image has no entrypoint that creates a database.
So the PostgreSQL helper runs its own `initdb` in the container, with these options:

| Option | Reason |
| --- | --- |
| `initdb --no-sync` | `initdb` does not wait for its files to reach the disk. The server is temporary. |
| `fsync=off` | The server does no crash recovery, so it does not force writes to the disk. |
| `full_page_writes=off` | The server does no crash recovery, so WAL holds no full pages. |
| SCRAM-SHA-256 for TCP logins, local socket logins refused | Each login sends a password over the network, as a product client does. |
| `ssl=on` with a new self-signed certificate | The product client requires verified TLS. The URL uses `sslmode=verify-full`. |
| `wal_level=logical`, and a replication line in `pg_hba.conf` | Change capture tests read logical replication. |

Synchronous commit stays on, so logical decoding reads the WAL as soon as a commit returns.
The server listens on a random port of `127.0.0.1`.

`Postgres` gives these functions:

- `admin_url()` gives the administrator URL of the `postgres` database.
- `database_url(database, login, password)` gives a URL for an existing database and login.
- `create_database(name)` creates an empty database and returns its administrator URL.

The `wamn_test_infrastructure::database` module applies the rendered database charts.
`bootstrap_system(postgres)` returns the system database administrator URL.
`bootstrap_project(postgres, name)` returns the project migration login URL.

The helper waits until a client connects.
Over 10 runs one after another, the median start time of PostgreSQL is 1.05 seconds.

The file store tests start their own MinIO container with `docker run`.
`crates/env/tests/support/files.rs` pins its image. At the end of the test, it removes the container.

## Ignored tests

A test that needs a resource that `cargo test` does not supply is ignored.
Its marker names each need: `#[ignore = "requires: NAME, NAME"]`.
Cargo prints the reason with each ignored test.
A target sits in the tier of its strongest resource.

| Name | Need |
| --- | --- |
| `docker` | A running Docker daemon. The test starts its own containers. |
| `bin:helm` | `helm` on `PATH`. The test renders chart templates with `helm template`. |
| `bin:cargo` | `cargo` on `PATH`. The test builds a guest workspace. |
| `bin:docker` | The `docker` command on `PATH`. |
| `bin:gcloud` | The `gcloud` command on `PATH`, with a login that has the [operator permissions](gcp.md#operator-permissions). |
| `bin:gzip` | The `gzip` command on `PATH`. |
| `bin:mkfifo` | The `mkfifo` command on `PATH`. |
| `cluster` | An installed platform on a kind cluster. |
| `env:NAME` | The environment variable `NAME`, set to the input that the test reads. |

To run one ignored test, give its exact name:

```bash
cargo test -p <package> --test <target> <test> -- --ignored --exact
```

For a test in a library target, use `--lib` in place of `--test <target>`.
An exact filter that matches no test still passes. Make sure that the result names one executed test.

### Org setup on Google Cloud

`google_cloud_org_and_registry` changes real Google Cloud resources, so it needs the feature `google-cloud` of `wamn-platform-install`.
Without this feature, Cargo does not build the test, so the commands from `cargo xtask test-changes` never run it.
It makes the [certificate, records](gcp.md#org-certificate-and-addresses) and [registry grants](gcp.md#registry-read-access) of one org and one environment, without a cluster.
It reads the project from `deploy/charts/platform/values-gcp.yaml` and prints each write. A second pass in the test must make no write.
Get the approval of the owner before you run it.

```bash
WAMN_GOOGLE_ORG=<org> WAMN_GOOGLE_ENV=<env> cargo test -p wamn-platform-install --features google-cloud --lib \
  google_cloud_org_and_registry -- --ignored --nocapture
```

## Test helpers

Shared test helpers live in `wamn-test-infrastructure`, at `test-support/infrastructure/`.
It is a development dependency only.
A helper that one crate uses lives in the `tests/common/` directory of that crate.
For example, the deployment fixture of `app_routes_kind` lives in `tests/journey-tests/tests/common/`.
No crate in either workspace defines a `test-util` feature.
Tests use the production constructors with real inputs. Production code has no test-only constructor.

## Grant refusal tests

`wamn-grant-tests`, at `test-support/grant-tests/`, holds the grant refusal tests of every restricted deployed login.
Its targets are `project`, `system`, `credential_tables` and `transaction_identity`. Each test has the marker `requires: docker, bin:helm`.
The installers are `wamn_test_infrastructure::database::project()` and `system()`.

```bash
cargo test -p wamn-grant-tests -- --ignored
```

Each test starts its own PostgreSQL server.
It renders the database templates of the project or infrastructure chart with `helm template`.
It applies the rendered Cluster and Database resources as CloudNativePG does.
Then it installs the product SQL through the product functions.

Each test logs in as the real login.
The project logins are `wamn_migration`, `wamn_app_login`, `wamn_platform_login` and `wamn_cdc`.
The system logins are `wamn_identity_issuer_login` and `wamn_pooler_auth`.
The org login is `wamn_control_<digest>`. The environment worker login is `wamn_apply_env_<digest>`.
CloudNativePG gives these logins a client certificate. The test gives each one a password, because a grant depends on the role and not on the login method.

The tests make sure of these facts for each login:

- The login has no superuser, role creation, database creation or row-security bypass attribute.
- The login is a member of no role with one of these attributes.
- Only `wamn_cdc` has the replication attribute.
- The login holds no grant option.
- The test derives from the catalog each action outside the effective privileges of the login.
- Each such action runs in a rolled-back transaction, and the server refuses it with SQLSTATE `42501`.
- `PUBLIC` executes no security definer function.

The `project` and `system` targets also hold the cross-org row policy tests, the extension tests and the catalog checks of REFERENCES and function EXECUTE.

`wamn_system_reader` is a group with no deployed login. Its test enters the group with `SET ROLE`.

`credential_tables` makes sure that `wamn_app_login` has no grant on credential metadata, encrypted credential values, or OAuth tables.
It makes sure that `wamn_platform_login` can read `platform.credential_history`.
It also makes sure that PostgreSQL refuses reads from `wamn_app_login`.
`transaction_identity` binds identities with `wamn_postgres::bind_transaction_identity`. A bound identity holds for its own transaction only.
The migration and platform logins resolve a seeded platform principal through `platform.login_principal`.

## What a test asserts

A test stays only on two conditions. A realistic defect fails it, and nothing else rejects that defect more strongly.
The expected value of the test does not come from the code under test.

- Tests check returned values, error types, parsed contract fields and database changes.
- No test compares diagnostics, source text, DDL text or file contents to a string.
- Tests do not check test helpers with fabricated failures.
- A byte or digest test stays only for a persisted or wire contract, with an independent expected value.
- A schema rule is tested against the installed database: a refused write, a cascade or a `pg_catalog` fact.
- A new live test does not repeat an existing one. If a rule has no other test, extend the existing test.

### Decisions: retained text contracts

Exact text remains in the cases below, because the bytes or the literal are the public value under test.
The linked assertions hold the exact vectors. Do not copy those vectors into another fixture.
Do not use these exceptions for diagnostic wording.

- [Catalog serialization](../../crates/schema/src/ir.rs), `catalog_without_views_keeps_canonical_bytes`: canonical persisted bytes define identity. [Durable JSON identity](../../crates/digest/src/lib.rs) keeps numeric spelling, signed zero and canonical key order.
- [SHA-256 vectors](../../crates/digest/src/lib.rs) and [HMAC vectors](../../crates/http/src/authentication.rs): independent encoded vectors define the digest or the signature.
- Frozen serialized variants, refusal codes, media types, SQLSTATEs, token prefixes and protocol identifiers remain literal comparisons. Their owners include [SQL values](../../crates/scalar/src/lib.rs) and [identity protocols](../../crates/identity-protocol/src).
- [Manifest loading](../../services/edge/src/release_manifest.rs), `an_unsupported_format_refuses_with_the_frozen_literal`: the loader keeps the serialized refusal literal.
- [The log viewer](../../web/platform_ui/test/env.test.tsx) displays the supplied log bytes unchanged. The assertions read them from the recorded response.

Accessible control names select the action under test. They do not assert diagnostic wording, classes or geometry.
Secret-redaction checks search for the actual supplied secret. Payload round trips compare the original value of the caller.

## Local application business tests

`cargo xtask prepare-tests` builds `packages/target/wamn/edge-device` from the [device package](../../packages/fixtures/edge_device/README.md) and its grants for `wamn-edge` and the `edge_https` journey.
The [format 4 bundle](../architecture/components.md#edge-bundle) contains the `edge_device` guest, serving manifest, role grants and `edge-release.json`.
For `http_write`, set `WAMN_NATIVE_C_NATS_BIN` to the NATS server executable.
The `platform` and `topics` tests use Docker. They start NATS with the image of the platform chart and need no variable. The signed ingress route test in `wamn-plugin` reads the prepared `wasm32-wasip2/release/ingress.wasm`.

```bash
cargo test -p wamn-cli --test edge_bundle
cargo test -p wamn-edge --lib --test device --test store_and_forward
cargo test -p wamn-edge --test http_write -- --include-ignored
cargo test -p wamn-edge --test platform -- --ignored
cargo test -p wamn-edge --test topics -- --ignored
cargo test -p wamn-plugin --test signed_route
```

### Local saved-edit acceptance

No automated test runs the saved-edit case.
[Development loop](development-loop.md) gives the commands that build, publish and deploy one saved edit.

## Development on kind

The journey tests in `wamn-journey-tests` run on a local kind cluster through product commands.
The `smoke` and `waits` targets deploy the platform fixture.
Every journey requires the cluster and Helm.
The `control_logins` target needs a kind node that reaches `https://example.com/`.
Run `prepare-tests` and load its new exports before each `installed_digest` or `capture_window` run.
Read stored results through a read-only login and a port-forward.
Install the pinned kind binary before you run these commands. [Local platform prerequisites](deployment.md#local-platform)
For acceptance, let `cargo xtask preflight` create a fresh `wamn-local` cluster from the pinned node image.
Run `rollout` alone and first on that cluster.
The test applies two environments, then runs rollout twice with the installed bundle.

```bash
cargo xtask preflight --chart <bundle>
cargo xtask journey-cluster --chart <bundle>
cargo test -p wamn-journey-tests --test rollout -- --ignored
```

After `rollout` passes, run each remaining journey target separately.
For `host_handover`, use the [two-worker procedure](#host-handover) below.
Use the file name without `.rs` from `tests/journey-tests/tests` as `<name>`.
`journey-cluster --system-database-instances <n>` defaults to one instance.
The chart accepts one or at least three. Changing the count redeploys the platform.
Setup waits for the requested number of ready system database instances.
With three or more instances, setup also runs two pods each of the CloudNativePG operator, the barman-cloud plugin and the control of each org.
Each run replaces the key of the local object store. Before you run the command again on the same cluster, wait until the first system backup is complete.
If you do not wait, that backup fails, and CloudNativePG starts the next one only at the next scheduled time.
Run `system_failover` alone on a fresh cluster with three instances. Only `smoke` may run before it.

```bash
cargo xtask journey-cluster --chart <bundle> --system-database-instances 3
cargo test -p wamn-journey-tests --test system_failover -- --ignored --nocapture
```

The journey revokes an org administrator's access and deletes the primary pod while users sign in and control creates projects.
It checks the new primary, replacement pods, streaming replicas, confirmed writes, renewal of every successful sign-in, continued access refusal and identity and control restarts.
After setup it waits a minute for the password request limits to reset, then rotates through four users.
Each loop measures `outage_ms` from the start of the first failed attempt to the start of the attempt following the last failure (zero without failures), with one-second resolution for writes and four-second resolution for sign-ins.
It prints request gaps, failure counts, promotion and readiness times and container restart counts.
Set `WAMN_RESULTS` to save these measurements and individual attempts in `$WAMN_RESULTS/system-failover/summary.json`.

Give `backup_restore` and `system_restore` separate, fresh journey clusters. Run each alone.
`backup_restore` checks the default backup settings and status. It deletes the project database and its volumes, restores the database, then restores it to a specific time.
Run `system_restore` also with `--system-database-instances 3`. It checks the system backup, then deletes the system database and its volumes.
It makes sure that deploy requires a database choice, that restore ends old sessions and that a second deploy keeps the new session.
It then deletes the project data and makes sure that the Cluster and ObjectStore are gone.
Recreate the cluster after either test before you run another journey.
Run `throttle` alone on a fresh journey cluster. It changes WAL retention in its project, stops and restarts the reader, and interrupts host sampling.
It prints aggregate results and saves them to `$WAMN_RESULTS/throttle.json` when you set `WAMN_RESULTS`.

Before you run `tracker`, prepare its inputs. [Tracker prerequisites](#tracker-prerequisites)

```bash
cargo test -p wamn-journey-tests --test <name> -- --ignored
```

`cargo xtask preflight` checks the charts before a platform deploy.
It renders the charts and the env namespaces, SQL Jobs, access rules, network policies, and quota objects.
It checks that chart images resolve and that wamn containers accept their arguments with the rendered user and group IDs.
Then it sends every object to the kind API server in a server-side dry run.
For each restricted namespace, it also dry-runs Pods and supported built-in workload templates in a temporary namespace with the same Pod Security labels.
The kind journeys exercise pods that operators generate after deployment.
Without `--chart <bundle>`, it builds a bundle under `target/preflight`.
With `--print-cluster-requests`, it prints the cluster requests and does not read the cluster.

`cargo xtask journey-cluster` creates the platform that the tests use.
It creates or reuses the `wamn-local` cluster and its registry on port 5001.
The registry survives cluster deletion. During setup, `journey-cluster` removes the old tracker web manifest for the version in `packages/apps/wamn_issue_tracker/web/package.json`.
This lets `tracker` push a new build under the same immutable tag.
If the cluster CNI does not enforce NetworkPolicy, it fails.
It uses the bundle that `--chart <bundle>` names, or builds one under `target/journey/bundle`.
It runs `wamn platform deploy` if the bundle changes or the admission binding needs `Deny` for the refusal journey.
It records container restarts, and fails only on a platform pod that never becomes ready.
Then it creates the read-only observer login on the system database.
It replaces the `kubeconfig` and `observer-password` files for `wamn-local` with mode `0600` files.
The files go in the mode `0700` folder `$XDG_RUNTIME_DIR/wamn-journey`.
If `XDG_RUNTIME_DIR` is absent, it uses `~/.local/state/wamn-journey`.
It records the paths in `target/journey/cluster.json`.
A missing file or entry fails the test.

Each test calls `journey-inputs` in the `xtask` binary to prepare the org namespace, pull Secret and, when logs are on, the log reader Secret.
It creates its own org with `wamn org create` and a unique owner email, then opens the owner session.
It creates the project through `project.create`.
The test calls `journey-inputs` again to prepare the environment namespace and pull Secret.
For local encryption, it also creates the environment OAuth encryption key.
Retries keep existing keys.
The pull Secrets contain empty entries for the publishing and pod addresses.
Then it provisions the environment with `wamn env create` and applies it with `wamn env apply`.
At most 4 tests hold an org at one time.
At the end of a test, `wamn env deactivate-project` tears down its project deployment and retains its data for recovery.
The suite runs all cleanup commands. A cleanup error makes the journey fail even when evidence capture is off.
If the journey already failed, the suite keeps its original failure and reports the cleanup failure in the test output.
If capture is enabled, the suite saves traces and NATS diagnostics before cleanup for every journey.
It saves extra diagnostics before cleanup if the journey fails, or afterward if only cleanup fails.
The org stays.

Run the `nats_outage` target alone because it stops every platform NATS member.
Cargo runs the test targets one after another, so the command above runs it alone.
Do not run it beside another journey run.

Before each group of journey targets, recreate `wamn-local` with the same bundle.
The org and env pods keep their resource requests after deactivation, so each journey leaves less capacity for the next.

```bash
kind delete cluster --name wamn-local
cargo xtask journey-cluster --chart <bundle>
```

### Console journey

The Rust test `console` drives Chrome through `tests/journey-tests/browser/console.mjs` with `playwright-core`.
The journey also covers the connection forms. Run it only when a block names it.
Run these commands from the repository root.

```bash
pnpm install
cargo xtask journey-cluster --chart <bundle> --console
```

`--console` builds the console, publishes it to the local registry and pins its digest in the org chart.
Without this option, setup stays the same.
Set `WAMN_CHROME` to the path to Chrome or Chromium. The tests install no browser.
[Set `WAMN_RESULTS`](#capture-a-run) before the run.

Control refuses private addresses. Start a quick Cloudflare tunnel to the local responder in another terminal.
Replace `<listen>` with the local address and port.

```bash
cloudflared tunnel --url http://<listen>
```

Create a private JSON file with mode `0600`. Set `WAMN_HTTPS_RESPONDER` to its path.
Use the tunnel host name for `host`, the same local address and port for `listen` and a fresh secret for `token`.

```bash
cargo test --locked -p wamn-journey-tests --test console -- --ignored
```

On failure, the test saves a screenshot and console errors in `$WAMN_RESULTS` without query values.
After the run, stop the tunnel and delete the private file.

### Database tuning

Complete the journey prerequisites and [set `WAMN_RESULTS`](#capture-a-run).
Run this test alone on a fresh cluster.

```bash
cargo xtask journey-cluster --chart <bundle>
cargo test -p wamn-journey-tests --test database_tuning -- --ignored
```

The test records each command result, the Cluster and instance changes, and a fresh `at_return` snapshot in `$WAMN_RESULTS/database-tuning/steps.json`.
An ordinary apply failure fails the test even if the settings arrive later.
Only the interrupted step retries. The test keeps reading during the five-second pause after each failed return.
The 15-minute limit applies only to starting a retry. Each command gets its own timeout.

Each attempt measures `apply_ms` and `settings_ms` from its own start. `apply_ms` marks when the command returns.
`settings_ms` marks the start of uninterrupted matching readings on all instances.
It is zero if those readings began before the attempt.
The test allows ten minutes for 30 seconds of matching readings after return.
If the settings do not settle, `settings_ms` stays null.

Once the settings settle, ordinary attempts and the successful interrupt retry record `restart_after_return` for each instance.
A later restart alone does not fail the test.
Only the successful retry records `settings_from_first_ms`, the time from the first attempt to the start of uninterrupted matching readings.

### Host handover

Prepare two platform bundles that differ only in the host image.
Set `BUNDLE_A` and `WAMN_HANDOVER_BUNDLE` to their absolute directory paths.
Export `WAMN_HANDOVER_BUNDLE` and [set `WAMN_RESULTS`](#capture-a-run).
Run each case alone on a fresh cluster after the usual journey prerequisites.
Start with no cluster named `wamn-local`.

```bash
kind create cluster --name wamn-local --config deploy/kind/kind-config-host-handover.yaml
cargo xtask journey-cluster --chart "$BUNDLE_A"
cargo test -p wamn-journey-tests --test host_handover -- --ignored --exact one_host_pod_handover
```

Delete the test cluster with `kind delete cluster --name wamn-local`.
Repeat the commands with `two_host_pods_handover` in the last command.
Each case pins the second bundle and runs `wamn platform rollout` during public reads.
Find the results in `$WAMN_RESULTS/host-handover/<test-name>/`.
Times use UTC milliseconds since the Unix epoch.
The request file lists completed reads in completion order.
Use the start time and request number for failure sequences.

### Tracker prerequisites

If `prepare-tests` did not build the tracker package for this run, build it before either `tracker` test.
Set `WAMN_KCL` to the KCL executable or put `kcl` on `PATH`. [KCL installation](building.md#package-manifests)

```bash
cargo run --locked -p wamn-cli --bin wamn -- build packages/apps/wamn_issue_tracker
```

Before `tracker_inventory_mvp_reaches_done`, build the tracker web artifact from the repository root.
Use the pinned Node and pnpm versions. [Building](building.md)
Run `pnpm install` once per checkout from the repository root.

```bash
cargo xtask platform-ui-openapi
cargo run --locked -p wamn-cli --bin wamn -- web build --package packages/apps/wamn_issue_tracker
```

### Kind smoke run

After preflight and cluster setup, set `WAMN_RESULTS` as shown in [Capture a run](#capture-a-run).
Run the smoke and cross-org network cases.

```bash
cargo test --locked -p wamn-journey-tests --test smoke -- --ignored
cargo test --locked -p wamn-journey-tests --test isolation envs_in_two_orgs_are_isolated -- --ignored --exact
```

The certificate case makes sure that Bundles distribute public roots and that Helm records contain no CA private keys.
The authorization case reviews access for every service account in the source org and its Helm namespace.
It requires access to be denied in the other org and its Helm namespace.
Record each executed case name and the ignored and filtered counts.
If a command runs zero cases, the smoke run is incomplete.

### Platform and environment apply on kind

[Local platform](deployment.md#local-platform) gives the `wamn platform deploy` procedure.
For manual environment apply, follow the [CLI procedure](deployment.md#apply-projects-to-an-environment).
`cargo xtask kind-cluster-create` creates or reuses the `wamn-local` cluster and its registry on port 5001.

The workflow journey replaces one NATS member and waits for all members to become ready.
A web request succeeds and a data change starts a workflow that completes.
The host pods keep their UIDs and container restart counts.
Native application, identity, and session tests run at their own tiers.

## Deployed queue recovery on wamn-dev

Use the deployed wamn-dev environment for this manual case.
Run a published workflow with a final Cloud Storage write and no SQL steps.
Wait until the run shows `running`.
Before the host writes the object, send SIGKILL to the `wamn-host` process from a node debug pod.
Keep the pod in place so that Kubernetes can restart its container.

Run this query once a second with a read-only login to observe the run and its queue row.

```sql
SELECT r.status, r.fail_type, r.updated_at,
       q.lease_generation, q.attempts, q.lease_owner, q.lease_expires_at
  FROM wamn_run.run AS r
  LEFT JOIN wamn_run.run_queue AS q USING (run_id)
 WHERE r.run_id = '<run id>';
```

The container restarts in the same pod. The run waits for its 30-second lease to expire.
The restarted host leases the run with the next lease generation.
Make sure that the run status is `completed` and that it has no failure type.
Make sure that the queue row is gone and that the bucket holds one object for that run.
The stopped attempt writes no object. Recovery needs no operator action.

## Capture a run

Ordinary tests need no result directory.
Report the command, the source revision, and the pass, fail or skip outcome.
Run output stays local and does not go into the checkout.
For a command that needs a result directory, create a temporary one:

```bash
export WAMN_RESULTS="$(mktemp -d)"
```

If `WAMN_RESULTS` is unset or empty, the suite skips capture.
The web smoke journey fails if `WAMN_RESULTS` is unset or empty.
If it names a directory, the suite creates a folder there for every passing or failing journey on kind.
It captures traces and NATS diagnostics before cleanup.
The file `traces.jsonl` contains one OTLP JSON batch per line.
The suite records the collector file's byte offset before the journey.
It seeks to that offset and streams complete batches through the end of the line that contains its marker span.
It skips the first batch if it started before that offset.
The shared collector can include spans from concurrent journeys.
The suite reads the file through the collector pod's `trace-reader` container.

After the journey ends, the suite waits five seconds for the OpenTelemetry SDK batch delay.
Then it sends a unique marker span to the collector through its loopback OTLP HTTP receiver.
If the marker does not appear on a complete line within 30 seconds or the collector pod changes, capture fails.
Capture keeps the URL attributes as the collector wrote them, subject to credential masking in the captured batch.
[Collector URL rules](deployment.md#collector-url-queries)
Control worker Jobs export spans.
The SQL Jobs for system, org, and environment provisioning, org activation and deactivation, and rollout listing export no spans.
The first-owner invitation Job also exports no spans.

The suite reads the NATS loopback monitoring port at `127.0.0.1:8222` through Kubernetes pod exec.
The `nats/` folder contains these files for each member.

- `<pod>.jsz.json` lists JetStream accounts, streams, and consumers other than direct consumers.
- `<pod>.accountz.json` lists the server's accounts.
- `<pod>.routez.json` lists the server's routes.
- `<pod>.log` and any available `<pod>.previous.log` contain server logs from the journey start.
- Before the outage, `<pod>.before-outage.log` contains each member's current logs from the journey start.
- If a member restarted before the outage, `<pod>.before-outage.previous.log` contains its previous logs from the journey start.

The outage steps continue after a log capture error.
NATS uses debug logging on kind. Identity logs the account public key and the claim's issue time.

If the journey, capture, or cleanup fails, the suite also records pod logs and Kubernetes events.
It includes the previous logs of restarted containers.
It also records WorkloadDaemonSet, Workload and CloudNativePG Cluster status.
The capture covers the org, environment and project namespaces, plus `platform` and `kube-system`.
Helm history contains revision, time, state, chart and app version.
Helm status contains release name, namespace, revision, state and deployment times.
The capture omits Helm notes, values, manifests and Kubernetes Secret data.
Pod logs, events and resource status keep references such as Secret names and token types.
The suite masks credential assignments with a value, credentials in URLs, tokens and PEM blocks.
It also masks the observer password.
A capture error, panic, or timeout fails the journey after cleanup.
If the journey already failed, the suite keeps its original failure and reports the capture failure in the test output.

Set `WAMN_RESULTS` before running the journey tests.
You can change the result directory between runs on the same kind cluster.
Pass the path of an existing bundle to reuse its images.
Use a fresh cluster for the sequence below.

```bash
cargo xtask journey-cluster --chart <bundle>
cargo test --locked -p wamn-journey-tests --test rollout -- --ignored
```

After `rollout` passes, run each remaining target with `--locked --test <name>` as above.
Keep the source unchanged while a command runs.
Keep credentials in private files and out of shared output.
[Result interpretation](../testing/evidence.md) defines passes, failures and unexecuted cases.

### Acceptance runs

Run every non-cluster step in an acceptance run even if one fails.
Report every failure together in one report, with its log lines.
Do all the diagnosis that the failures need in the same pass, without further approval.
This diagnosis includes single-case reruns that keep their artifacts, and builds of the same case at the base commit.
Stop a cluster stage at its first failure.

## Application generation and SQLx

`cargo xtask prepare-tests` builds every application for a test run.
To build selected packages, use `wamn build` ([building](building.md#wamn-build)):

```bash
cargo run --locked --offline -p wamn-cli --bin wamn -- build \
  packages/fixtures/platform_fixture packages/fixtures/platform_fixture_overlay
```

Give each base before its overlays.
The output goes to `packages/target/wamn/<package>`, and Git holds none of it.
The crate `wamn-fixture-package` states the platform fixture paths, so a test reads them without a literal of its own.
Do not edit generated Rust directly.

The compiler checks every emitted statement against the committed SQLx descriptions before it writes the bindings.
The compiled package records parameter types, result columns, relation names, insert flags, constraints and transaction needs.

### wamn build

The live build tests in `wamn-codegen` have the marker `requires: docker`.

```bash
cargo test --locked --offline -p wamn-codegen --test build_live -- --ignored
```

Each test copies the platform fixture into its own directory and builds it against its own server.
The build creates and drops its own verification database on that server.

### Web packages

The web packages form one pnpm workspace, which `pnpm-workspace.yaml` at the repository root lists.
Use pnpm for every command of these packages, not npm.
Install all of them once, at the repository root:

```bash
pnpm install
```

The workspace has one lock file, `pnpm-lock.yaml`, at the repository root.
The platform UI scripts write their OpenAPI documents with `cargo xtask platform-ui-openapi` before they run.
So these scripts need the Rust toolchain, and the first run compiles xtask.

Prettier formats the hand-written web code, and ESLint lints it.
One configuration for each tool is at the repository root: `.prettierrc.json`, `.prettierignore` and `eslint.config.js`.
To make sure that the code is formatted and has no lint errors, run this at the repository root:

```bash
pnpm run lint
```

The command fails on a lint error but not on a lint warning.
To format the code, run `pnpm run format` at the repository root.

### Web runtime

The runtime is hand-written TypeScript, and its own tests run under Node.
To compile the runtime and its tests, run:

```bash
cd web/runtime && pnpm run lint
```

To run its tests, run:

```bash
cd web/runtime && pnpm test
```

The tests read the case table at `web/runtime/test/classification-cases.json`.
If you change the table, run these tests.

### Platform UI

`web/platform_ui` owns the Solid 2 shell and screens for the org console.
After the workspace install, run these commands from the repository root:

```bash
pnpm --filter @wamn/platform-ui lint
pnpm --filter @wamn/platform-ui test
pnpm --filter @wamn/platform-ui build
```

The live client test starts the native control HTTP handlers and uses a private PostgreSQL container.
Install Docker and the web packages before you run the test.
Make sure that `helm` is on `PATH`.

```bash
pnpm --filter @wamn/platform-ui run generate:clients
pnpm run wfe:build
cargo test --locked --lib -p wamn-control generated_org_client_live -- --ignored --nocapture
```

### Platform sign-in and application screens

Browser sessions use the installed web, identity and control services.
Use the [development loop](development-loop.md) to publish and deploy an application before you open its screens.

## Cleanup

The test drops each PostgreSQL container at its end. Then testcontainers removes the container and its anonymous volumes.
A test process that is killed, for example with SIGKILL, does not remove its containers.
To find leftover test containers, run:

```bash
docker ps -a --filter label=org.testcontainers.managed-by=testcontainers
docker ps -a --filter name=wamn-files-
```

The second command finds the MinIO containers of the file store tests.
Remove only the containers that your run created, by their exact ID:

```bash
docker rm -f -v <container id>
```

Make sure that no other test run is active before you identify a container as yours.
Never use `docker prune`, broad image removal or name-substring cleanup.

For a cluster, find the clusters that your run created with `kind get clusters`.
Delete only those clusters:

```bash
kind delete cluster --name <cluster>
```

Manual platform cleanup keeps the shared build registry, as [deployment](deployment.md#cleanup) describes.
Never remove a cluster that another session created.
Use explicit cluster names, kubeconfig paths and contexts for Kubernetes and Helm commands.

Report unresolved cleanup failures.
Before you remove a worktree, keep its source changes and branch.
Remove only that worktree and its own target directory, after no process uses them.

### Run records

Keep the records of each merge run and kind run in `/var/tmp/wamn-records/<branch>/<head>/`.
A record set holds the head, the selection, the phase times, the summary rows and the timing lines of each cargo log.
It does not hold whole logs. It holds no credential, token or Secret value.
[The build time report](build-time-2026-12-17.md#b7-numbers-that-the-next-required-merge-run-must-record) lists the numbers that a record set holds.
The merge cleanup removes the worktree, its targets, its bundles and its work folders. It does not remove `/var/tmp/wamn-records`.
The close reason of the bead names the record path.
The owner decides when a record set is deleted.

## Host and package runtime

Run the lifecycle tests of the combined host:

```bash
cargo test --locked --offline -p wamn-host --bin wamn-host host::tests::
```

For authorization, component execution and database behavior, run the [local application business tests](#local-application-business-tests).
