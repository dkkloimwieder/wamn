# Build time report, 2026-12-17

Bead: wamn-w1l8n. This report reads the merge run and the kind run of branch `wasmcloud-2-14` at head `c9cb8700d`.
It uses only records that survived the merge cleanup of that branch. No build, test or cluster run was done for this report.

## Sources

The merge cleanup on 2026-12-17 deleted `/var/tmp/wamn-rt/wc`.
That folder held the cargo log of each row, the kind logs and the complete summary files.
These records survived:

- The session transcript. It holds the start time of each run script, the time of each completion notice and every summary row that was printed.
- The notes and the close reason of bead wamn-z397k.
- The Docker build history of the `wamn-platform` builder.
- The run scripts, which give the commands and their order.

All times are UTC. A difference of two recorded times counts as measured.
"Not recorded" marks a number that no surviving record holds. This report contains no estimate.

## B1. Merge run

The run started at 11:33:03 and ended at 12:25:41, which is 3,158 s. The recorded phases add up to 3,157 s.

| Phase | Time | Source |
|---|---|---|
| `cargo xtask test-changes --base origin/main` | 20 s | measured |
| `cargo xtask prepare-tests` with its PostgreSQL container | 80 s | measured |
| `cargo xtask platform-ui-openapi` | 1 s | measured |
| `cargo test --workspace --no-run`, root workspace | 358 s | measured |
| `cargo test --workspace --no-run`, packages workspace | 39 s | measured |
| 76 ordinary rows, 921 tests passed | 2,326 s | measured |
| 76 ignored rows, 275 tests passed | 333 s | measured |

The selection had 96 rows. The run left out the 20 `wamn-journey-tests` rows, because the kind run covers them.
The summary had 154 rows: 2 no-run rows, 76 ordinary rows and 76 ignored rows.

Build outputs when the run began:

- The cargo target `~/.cache/wamn-target/wc-sel` did not exist. The run created it.
- The shared kache store existed. Its contents and its hit rate are not recorded.
- The changed-package run at 05:39 ran `prepare-tests` in the same worktree. Its outputs under `packages/target/wamn` were there. Whether the merge run reused any of them is not recorded.

21 of the 154 rows survive:

| Row | Tests | Time |
|---|---|---|
| ws-root-norun | none | 358 s |
| ws-packages-norun | none | 39 s |
| wamn-app-unit | 3 | 16 s |
| wamn-app-ignored | 0 | 0 s |
| wamn-authentication-unit | 13 | 159 s |
| wamn-authentication-ignored | 3 | 8 s |
| wamn-authority-unit | 7 | 17 s |
| wamn-authority-ignored | 0 | 1 s |
| wamn-blobstore-unit | 37 | 113 s |
| wamn-blobstore-ignored | 0 | 1 s |
| wamn-broker-unit | 9 | 3 s |
| wamn-broker-ignored | 1 | 1 s |
| wamn-build-unit | 20 | 139 s |
| wamn-build-ignored | 0 | 1 s |
| wamn-build-output-unit | 4 | 12 s |
| wamn-build-output-ignored | 0 | 0 s |
| wamn-cdc-reader-unit | 20 | 82 s |
| wamn-cdc-reader-ignored | 1 | 3 s |
| wamn-cli-unit | 19 | 100 s |
| wamn-cli-ignored | 0 | 0 s |
| wamn-codegen-unit | 123 | 199 s |

The 10 surviving ordinary rows took 840 s. The other 66 ordinary rows took 1,486 s together.
The 9 surviving ignored rows took 15 s. The other 67 ignored rows took 318 s together.

| Number | Value |
|---|---|
| The ten slowest rows | not recorded |
| Compile and link time of each row | not recorded |
| Test run time of each row | not recorded |
| Zero-test rows among the 19 surviving package rows | 6, all ignored rows, 3 s together |
| Zero-test rows among the other 133 package rows | not recorded |

The slowest surviving rows are `wamn-codegen-unit` (199 s), `wamn-authentication-unit` (159 s), `wamn-build-unit` (139 s), `wamn-blobstore-unit` (113 s) and `wamn-cli-unit` (100 s).

The changed-package run before review also survives. It ran at 05:38:58 to 05:51:57, which is 779 s, in the new target `wc-pkg`.
Its 10 rows for edge, engine, host, kubernetes and plugin took 524 s and passed 190 tests.
The other 255 s covered `test-changes`, `prepare-tests` and OpenAPI. Their split is not recorded.

## B2. Kind run

The kind work ran from 12:26:04 to 18:18:49, which is 21,165 s (5 h 52 min 45 s).

| Part | Start | End | Time |
|---|---|---|---|
| Bundle A, bundle B, first kind attempt to its red preflight | 12:26:04 | 13:05:19 | 2,355 s |
| Kind run with every journey | 13:05:29 | 17:50:58 | 17,129 s |
| Lifecycle run after a fresh `prepare-tests` | 17:51:28 | 18:18:49 | 1,641 s |

The first attempt stopped because preflight did not resolve `docker.io/traefik:v3.8.0`. The second attempt passed preflight.
Each journey ran on a new cluster. Each journey time is the `cargo test` step alone.

| Journey | Result | Time |
|---|---|---|
| rollout | 1 passed | 425 s |
| workflows | 1 passed | 252 s |
| app_routes_kind | 6 passed | 548 s |
| capture_window | 1 passed | 153 s |
| control_logins | 1 passed | 242 s |
| database_tuning | 1 passed | 1,571 s |
| host_contracts | 5 passed | 507 s |
| installed_digest | 2 passed | 197 s |
| isolation | 3 passed | 457 s |
| lifecycle | 8 passed, 1 failed | 1,446 s |
| lifecycle, retry | 8 passed, 1 failed | 1,495 s |
| nats_outage | 1 passed | 388 s |
| poolers | 3 passed | 233 s |
| request_path | 2 passed | 213 s |
| smoke | 5 passed | 432 s |
| throttle | 1 passed | 230 s |
| tracker | 2 passed | 442 s |
| waits | 1 passed | 417 s |
| write_log | 3 passed | 446 s |
| host_handover one_host_pod_handover | 1 passed | 732 s |
| host_handover two_host_pods_handover | 1 passed | 1,077 s |
| inventory | 1 failed | 470 s |
| inventory, retry | 1 failed | 562 s |
| lifecycle after a fresh `prepare-tests` | 9 passed | 1,407 s |

Lifecycle failed because `installed_digest` left a fixture tag in the local registry. Bead wamn-jsisl records it.
Inventory failed on the open bead wamn-n1pa1.

The 23 steps of the complete run took 12,935 s. The retries took 2,057 s of that.
The other 4,194 s of the run covered this work:

- `prepare-tests` three times
- the journey no-run build, OpenAPI, `pnpm install` and the tracker web build
- preflight
- 23 cluster setups, each with `kind delete cluster` and `cargo xtask journey-cluster`, and `kind create cluster` for the two handover cases
- 23 snapshots of pods, events, images and CRDs

The split of the 4,194 s is not recorded.
In the lifecycle run after a fresh `prepare-tests`, the cluster log was last written at 17:55:21, 233 s after the start.
So `prepare-tests`, the journey no-run build and one cluster setup took 233 s or less together.

| Number | Value |
|---|---|
| Setup time of each cluster | not recorded |
| Final teardown with `kind delete cluster` | not recorded |
| Time of each `prepare-tests` in the kind run | not recorded |
| Time of preflight | not recorded |

## B3. Image builds

The Docker build history gives these builds for bundle A and bundle B:

| Image | Start | Time | Build steps | Cached |
|---|---|---|---|---|
| host | 12:29:34 | 1,387 s (23 min 7 s) | 28 | 11% |
| control | 12:52:41 | 5.9 s | 31 | 55% |
| identity | 12:52:47 | 3.6 s | 26 | 58% |
| edge-web | 12:52:51 | 362 s (6 min 2 s) | 26 | 54% |
| bundle B host image, the same image plus one label | 12:58:56 | 0.7 s | 5 | 0% |

`cargo xtask build-platform` in `xtask/src/platform.rs` does its work in this order:

1. It publishes the Modbus component.
2. It builds the guest components and the palette components, and pushes the palette components.
3. It builds the four images one after another, in the order of `IMAGES`: host, control, identity, edge-web.
4. It pushes the guest components.

Step 1, step 2 and the compile of `xtask` in the new target `wc-b` took 210 s together, from 12:26:04 to 12:29:34. Their split is not recorded.
Bundle A ended between 12:58:53 and 12:58:56. So bundle A took 1,969 s to 1,972 s, and the host image was 70% of it.
The time of the stamp-only build of bundle B is not recorded.

The Docker cache mount of the Rust target has the id `wamn-root-target-native-${WAMN_CHECKOUT_KEY}`.
`checkout_key` in `xtask/src/tasks.rs` makes that key from a hash of the worktree path.
So the first image build at a new worktree path starts with an empty Rust target inside Docker.
The owner ruling on wamn-mhgvz (2026-10-20) says: "Cold build per new lane is the accepted cost."

Earlier host builds in the same history, oldest first for each worktree:

| Worktree | Host build times |
|---|---|
| pl | 16 min 57 s, then 3.1 s with no source change |
| lo | 26 min 56 s |
| le | 28 min 40 s, then 20 min 0 s |
| nt | 33 min 32 s, then 10 min 23 s |
| wc | 23 min 7 s |

Whether the Docker cache mount was empty at each first build is not recorded.

## B4. Cost of one cold worktree

A cold worktree here is a new worktree path with a new cargo target and the shared kache store.

| Item | Time | Source |
|---|---|---|
| `git worktree add` and `git submodule update --init --recursive` | not recorded | |
| `test-changes`, which includes the `xtask` compile | 20 s | measured, merge run |
| `prepare-tests` | 80 s | measured, merge run |
| OpenAPI | 1 s | measured, merge run |
| Root workspace no-run build | 358 s | measured, merge run |
| Packages workspace no-run build | 39 s | measured, merge run |
| `build-platform` before the first image, new target `wc-b` | 210 s | measured |
| Host image at a new worktree path | 1,387 s | measured |
| Control, identity and edge-web images | 371 s | measured |
| Bundle A from start to end | 1,969 s to 1,972 s | measured |
| Disk use of a new cargo target | not recorded | |
| kache hits and misses | not recorded | |

The measured items before any test row add up to about 2,470 s (41 min): 498 s of test builds and 1,972 s for bundle A.
Earlier merge runs printed 337 s and 350 s (2026-12-16) and 625 s (2026-12-15) for the root no-run build. Their target state is not recorded.

## B5. Candidates

### Keep compatible build outputs between worktrees

What changes: a new worktree starts from the cargo target or the Docker cache mount of an earlier worktree, not from an empty one.

Time saved: not recorded.
The host image at a new path took 1,387 s at 11% cached.
Second builds at the same path took 623 s (nt) and 1,200 s (le), but their sources changed between the builds.
No record shows a build at a new path with a filled cache mount.
For the cargo target, the 358 s root no-run build already uses kache. Its compile and link split is not recorded.

Risk: wamn-mhgvz found that a shared Docker target served stale crates to another checkout, because cargo decides freshness by file time.
A shared cargo target also keeps `env!(CARGO_MANIFEST_DIR)` paths of a removed worktree, which gave fixture `NotFound` failures before.
A copied target uses disk, and the machine must keep 150G free.

Needs: an owner ruling that replaces the wamn-mhgvz ruling, a rule for which outputs are compatible that does not rely on file times, and one measured build at a new path with a filled cache.

### Generate only the files that the packages workspace needs

What changes: before the packages workspace builds, `prepare-tests` generates only the application code.
It builds the fixture variants, the workflow service guest and the previous inventory package only when a selected row reads them.

Time saved: not recorded. It is at most 80 s for each merge run.
`prepare-tests` ran three times in the kind run and once in the lifecycle rerun. Those times are not recorded.
Its split among application builds, fixture variants with PostgreSQL, the workflow service guest and the previous inventory package is not recorded.

Risk: a test whose prepared input is missing fails. A wrong choice of inputs gives a red run.
Two modes of `prepare-tests` give two paths to the same inputs.

Needs: the time of each prepared input, and the inputs that each selected row reads. The `env:` markers of the journeys give that for journeys only.

### Batch compatible cargo test commands, and skip commands that run zero tests

What changes: `test-changes` prints one `cargo test` command for a set of packages with the same features, not one command for each package.
It leaves out a command that selects no test.

Time saved: not recorded.
The 152 package rows took 2,659 s, and each row starts cargo once. The cost of each cargo start, freshness test and link is not recorded.
The 6 zero-test rows that survive took 3 s together. The other zero-test rows are not recorded.

Risk: a batched command unifies features across its packages. A package then builds with features that it does not have alone.
The per-package rows exist to test each package alone, and the workspace no-run build exists for feature combinations (wamn-79b4s).
An exact filter that matches no test still passes. A skipped zero-test command must stay in the report, or a wrong filter stays hidden.

Needs: the compile, link and test time of each row, the list of zero-test commands, and a change to `test-changes`.

### Share one kind cluster and platform setup across journeys that allow it

What changes: the kind run creates one cluster for a group of journeys, not one cluster for each journey.
`running-tests.md` already allows a group: "Before each group of journey targets, recreate `wamn-local` with the same bundle."

Time saved: not recorded. It is less than the 4,194 s of setup in the complete run.
One `prepare-tests`, one journey no-run build and one cluster setup took 233 s or less together. The setup time of one cluster alone is not recorded.

These journeys cannot share a cluster:

- `database_tuning` runs alone on a fresh cluster.
- Each `host_handover` case runs alone on a fresh cluster with its own kind configuration.
- `rollout` starts on a fresh cluster.
- `nats_outage` stops every platform NATS member and runs alone.
- `installed_digest` and `capture_window` need a fresh `prepare-tests`. Bead wamn-jsisl shows that `lifecycle` after `installed_digest` also needs one.

The other 14 journeys took 6,335 s of test steps in the complete run.

Risk: org and env pods keep their resource requests after deactivation, so each journey leaves less capacity for the next. How many journeys fit on one cluster is not recorded.
A red journey can leave state that turns the next journey red, and the cause is then harder to find. A retry still needs a fresh cluster.
The new [kind runs](../testing/strategy.md#kind-runs) part limits a kind run to the named journeys. Most kind runs then have few journeys to group.

Needs: the setup time of each cluster, the cluster capacity after each journey, and a list of groups in `running-tests.md`.

### What the numbers support

No candidate has a measured saving. The image cache conflicts with the wamn-mhgvz ruling.
The smallest change that the numbers support is to record the lost numbers, as B6 and B7 propose. Then decide on the candidates.

## B6. Where run records are kept

Finding: the worktree cleanup at merge deleted the run records.
The cleanup removed `/var/tmp/wamn-rt/wc` with the worktree, the targets and the bundles, as the cleanup rule requires.
That folder was the only copy of the row logs and the summaries.

Proposal, not done: keep run records in `/var/tmp/wamn-records/<branch>/<head>/`, apart from the work folders.

- A record set holds `head.txt`, the selection, `phases.txt`, `summary.tsv` and a times file with the numbers of B7.
- It holds the timing lines from each cargo log, not the whole log.
- The merge cleanup removes the worktree, the targets, the bundles and `/var/tmp/wamn-rt/<name>`. It does not remove `/var/tmp/wamn-records`.
- The close reason of the bead names the record path.
- The owner decides when record sets are deleted.

## B7. Numbers that the next required merge run must record

For the worktree:

- the time of `git worktree add` and of `git submodule update --init --recursive`
- whether the cargo target exists at the start, and its size at the start and at the end
- the kache hit and miss counts at the start and at the end, from `kache stats`

For the merge run:

- the time of each phase, as now
- for each row: the time to the cargo `Finished` line, the test run time of each test binary and the total
- for each row: the number of tests that ran, and a mark for each command that ran zero tests
- the time of each prepared input in `prepare-tests`

For a kind run:

- in `build-platform`: the `xtask` compile, the Modbus publish, the guest and palette builds, each image and the final pushes
- the stamp-only build of bundle B
- each `prepare-tests`, the journey no-run build, the tracker web build and preflight
- for each journey: `kind delete cluster`, `kind create cluster`, `journey-cluster`, the test step and the snapshot
- the final teardown and the total

## Adopted

1. Run records go to `/var/tmp/wamn-records/<branch>/<head>/`, as B6 proposes. The merge cleanup does not remove that folder, and the close reason of the bead names the record path. [Run records](running-tests.md#run-records) gives the rule.
2. The next merge run or kind run that is required anyway records the numbers of B7. No run is done for this alone. The run scripts of root record them.
3. The changed-package run and the merge run of one worktree use one cargo target, `~/.cache/wamn-target/<worktree>-test`. The journey builds of a kind run use it too. The image bundle target `<worktree>-b` stays as it is.

The two runs do not need separate targets. They run the same `cargo test` commands with the same environment in the same worktree.
They never run at the same time, because the changed-package run ends before review and the merge run starts after it.
The target now stays on disk during review. The merge cleanup removes it. The machine still keeps 150G free.
A merge run then starts from a filled target, so its root no-run time no longer measures a cold target. The cold number in B4 stays the reference.

## Not adopted

- Keep compatible build outputs between worktrees. The saving is not recorded, and a shared target served stale crates before. The wamn-mhgvz ruling keeps one target for each worktree.
- Generate only the files that the packages workspace needs. The saving is not recorded and is at most 80 s for each merge run. A wrong choice of inputs gives a red run.
- Batch compatible cargo test commands, and skip commands that run zero tests. The saving is not recorded. A batched command unifies features, and a skipped zero-test command can hide a wrong filter.
- Share one kind cluster and platform setup across journeys. The saving is not recorded, and the cluster capacity after each journey is not recorded. The kind runs part already limits a run to the named journeys.
