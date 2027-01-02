# WAMN audit review: feedback and action plan

Dec 4, 2026 · @D Kloimwieder  

Project admin grants per environment (epic `wamn-cw49p`) merged on 2026-12-28. The OAuth callback now checks the admin right of the user who started the authorization (`wamn-f4ap6`). Role administration in the org console (epic `wamn-25b3k`, including `wamn-vx67j`) merged on 2026-12-28.

Four fixes (epic `wamn-fmmrt`) merged on 2026-12-29: mail links per org, revocations at full NATS storage, one reader for Kubernetes Secrets, and Helm history errors without the Helm output. One kind journey passed, `project_admin_reads_only_the_requested_app`.

Five corrections (epic `wamn-p0amx`) merged on 2026-12-29. The host refuses an empty command list (`wamn-bglau`). It stops after a control error and logs each failed phase (`wamn-ma497`). Generation refuses names that the platform uses, and the route data says which reads support changes (`wamn-01bwe`). An org admin sees the environments of a stopped project (`wamn-pykk7`), and Apply works while a project is stopped (`wamn-4n10u`). The serving manifest format is 14. One kind journey passed, `list_etags_follow_wal_changes`. Not run on GCP.

**Amended after external review:** current CDC rulings recorded, Decision 26 reduced to the immediate configuration work, retention/upgrade gaps added, and resolved CDC findings consolidated. Main reviewed at `4a7910656`; acceptance source checked at `feacb641d`. Runtime qualification remains separate.  
**Amended 2026-12-12 (evening), owner request:** this is now the one plan. The new section "Plan of work" owns the order and carries in the open work of `docs/plan/review-restructure.md`. Section 27.3 and decision 24.6 are rewritten to the capture rulings of that evening.  
**Amended 2026-12-13:** group A is done and on main at `34cf410d9`. Its results and the owner's rulings on them are in "Plan of work", group A, and in 27.3.

**Owning document.** This audit now contains the implementation plan for logging as well as the connection changes. Decision 8 owns the shared capability; decision 24.4 owns connection capture policy. The standalone logging spec is superseded. The earlier SQL connection-log proposal is withdrawn. Workflow design remains incomplete; this document establishes its logging/state boundary without declaring the workflow engine ready to implement.

Section 27 owns CDC/deployment findings, current rulings and acceptance. This amendment updates the owning audit without an implementation handoff. Decision 24.6 stands by owner ruling of 2026-12-12: a table is captured only when it is listed, and the publication itself lists the captured tables.

## Verdict

- **Connections and logging retain their unified architecture plan.** Use the standard guest logging interface, native structured events, stock Fluent Bit, immutable gzip JSON lines and a bounded DuckDB child process invoked by existing control. Connection request/response diagnostics use that same path. The correctness-first sequence now includes the December 12 CDC/deployment findings; independent producer work can continue.
- **The principal CDC/deployment simplification has landed in source.** Part 4 and DEP-01 have one publication path and one affected-project apply pass; PA-01/PA-02 have source fixes. Ruled direction: PostgreSQL 19 first, capture for the project's life, a capture setting fixed at creation, and a publication that lists the captured tables (27.3). The `FOR ALL TABLES` direction, the reader-side hold on unknown tables and the optional exclusion list are withdrawn. Acceptance still needs run evidence. [U1] [U2] [U3] [T1] [E1]
- **Durable state stays durable.** Integration state, idempotency claims, OAuth operational history and workflow execution state cannot depend on asynchronous diagnostic delivery. They keep their transactional owners. A common diagnostic interface does not require one database for every kind of record.
- **Operational configuration is independently applied data.** Decision 26 now prioritizes resource-aware PostgreSQL tuning through existing inputs and an effective-configuration hash in rollout. It retains validation and retry correctness, defers revision/provenance machinery, and uses the actual Run 14 profile as a starting fixture rather than a proven optimum. Decision 26 remains outside the current implementation block. [E2] [E5]
- **Keep the audit's concrete correctness work.** Callback admission, signed-header handling, authority projection, management-origin separation and system database backup remain actionable independently of the logging rollout. Logging makes failures visible; it does not repair them.
- **Severity remains a source-review judgment.** The earlier reviews found real defects and several performance concerns without measured impact. The tables distinguish source facts, inferences and unverified behavior; absence of a reproduced failure is not proof that an invariant is safe.
- **Source status is corrected.** Per-copy application release checks and the deploy worker's Workloads read permission are built on current main. The named two-host workflow test is a database/service test, not a real two-pod or rollout test. No cluster behavior is claimed from it.
- **Earlier owner decisions are retained unless explicitly amended here.** In particular: the fixed renewal grace window, management origin, CDC placeholder and primary-key rules remain. The December 11 change replaces the SQL connection-log design with the shared diagnostic pipeline, preserving connection defaults, payload limits and severity retention.

## Plan of work

This section is the one order of work for WAMN. It was added on 2026-12-12 at the owner's request: one document, then start.

**What it replaces.** The "Order of work" table in `docs/plan/review-restructure.md` (the repository plan), section 27.6 of this document, and the order inside the Action list. Those keep their detail. This section owns the order.

**Which document rules.** Where this audit and the repository plan both speak, this audit rules. It is newer and was checked against newer main. Where this audit is silent, the repository plan's work is carried in below, in groups E, F and H. This audit had no entry for any of that work before this amendment (F: no mention of Epic 7, `wamn-der5n`, T6, T7, T8, T16, the containment overlay or the role editor).

| Subject | Repository plan | This audit | Rules |
| --- | --- | --- | --- |
| Order of work | Inventory app, then Epic 7, then Epic 8. | Groups A to H below. | This audit. |
| Outcome of each connection call | A span in a durable trace store (T16, Connection events). | One shared log archive (decisions 8 and 24.4). No SQL table per call. | This audit. |
| Connection state changes | `platform.connection_event` rows (T16). Built (F, `deploy/sql/project-grants.sql`). | Durable state keeps its transactional owner. | Both agree. |
| Host shutdown | "Design the fix separately" (T16, X5). | Decision 1. | This audit. |
| Topic and Data change handlers in application code | W6. | Decision 25. | Data change merged 2026-12-24 (`wamn-j9zch`). Topic merged 2026-12-25 (`wamn-u2qhh`). |
| Change capture | Earlier text. | Section 27, with the rulings of 2026-12-12. | This audit. |
| Threat model, T6 to T8 targets, workflow design W1 to W13 | Owns them. | Does not restate them. | Repository plan, as reference. |

**How states were checked.** Main `4a7910656`. Acceptance branch `cnpg-1303` at `feacb641d`. Bead export `21813d1cb` (2026-12-11 10:09 UTC); beads made after it are not in the export, so their state is NV. **F** read in source, **I** inferred, **NV** not verified. No build, test or cluster run was made for this section.

**Owner priorities.** Correctness and security first. Then removal of accidental complexity. Then a deployed product. Workflows last. Benchmarks have ended.

**Order accepted on 2026-12-30.** First the faults `wamn-vux3x`, `wamn-uuoc0` and `wamn-jzz6h`. Then the [connection screens in the console](#f-product-carried-in), which are done since 2026-12-31. Next is the Google Cloud preparation (group E).

**Limits that hold for every group.** No kind or cluster run without the owner's authorization. No change to an upstream crate or operator. The GKE cluster `wamn` was deleted on 2026-12-12 (F, `docs/operations/gcp.md` on branch `inv-bench`), so group E needs a new cluster, which needs authorization inside the 150 USD per month budget.

### A. Done: PostgreSQL 19 and change capture

Main is at `34cf410d9` (2026-12-13). Results are from the agent's report; the code facts were read on main (F where marked).

| Step | Result |
| --- | --- |
| A1, the run on PostgreSQL 19 | `cargo test` passed. 13 of 16 journeys passed. No fault came from PostgreSQL 19, a migration, SQLx or the reader. |
| A2, rulings on the three reds | Workflows: the known NATS fault `wamn-6n6uf`, left for group G. Tracker: stale test state in the local registry, fixed in the run preparation. Inventory: see below. |
| A3, merge | The acceptance branch is on main. From `inv-bench` only documents were merged; its code stayed out. |
| A4, throttle test | Passed on kind. Refused: 0 of 464 below the first line, 662 of 816 between the lines, 20 of 20 above the second line, 16 of 16 with a stale sample. No reader restart. |
| A5, capture window test | Writes after the deploy returned: 2 of 2 have events, on the same capture. Writes between the migration and the publication update: 0 of 2. A row the migration wrote: 0 of 1. |
| A6, rest of DEP-02 | Built. One capture update per deploy. Capture exists from project creation and survives an empty list, a failed deploy and a plain delete. A later capture change is refused. |

**Owner rulings on the results (2026-12-13).**

- The capture window gets no design. See 27.3 for the rule. `wamn-cg56g` closes against it.
- The inventory journey stays red. The upgrade from its old revision is refused by the new rule, because commit `2cdd13bd3` changed `inv_trx` and `inv_trx_line` to excluded after they were created (F). When the inventory package next gets a new version, the journey's previous revision becomes main as of `34cf410d9` (`wamn-n1pa1`).
- After a plain delete the reader keeps running for an inactive project (F, `crates/env/src/env/delete.rs`, `release.rs::retain_reader`). It is left as it is and settled with "deactivation stops compute" in group B.
- `crates/env/src/capture_sql.rs::ensure_publication` builds its three statements from escaped names. This is a named exception to the rule against SQL built from text, because PostgreSQL takes no parameters there.

**Built in A6 that was not in the plan.** The operator at 1.30.3 cannot manage a Publication object with an empty table list. WAMN therefore creates the empty publication itself, owned by the capture login, and the chart's Publication object appears with the first captured table (F, `ensure_publication`, `deploy/charts/project/templates/publication.yaml`). A deploy reads the published tables from the database.

### B. Done: correctness and security

Group B is done at `d6b6392bc` (2026-12-13). The text and the spot checks below show the state before the build.

Each entry is ruled, or needs no ruling, and has no open point. The finding text and the code location are in the slice tables and the decisions. A Rust change here is checked by build and `cargo test`. A browser or TypeScript change is checked by the scripts the package already has (`lint`, `test`, `build` in `apps/platform_ui/package.json`). Journeys run in the next authorized kind run.

| Where | Work |
| --- | --- |
| Host | Slice 1: PC-01 (delete the wait for operator stops), AC-04. Slice 3: DS-01, DS-03, AC-03 (the HTTP path binds the caller's active role). Slice 4: CI-06 with AC-03 (SigV4 header order), CI-03, CI-07, AC-05 part 1. Slice 5: EF-07, EF-08, EF-10, NEW-3, AC-02. Decision 10 (blobstore keys as written, trailing `/` refused). Decision 11 (authentication before the body is read). Decision 12 (400 `schema-invalid` on native routes). |
| Control | Slice 4: CP-01, NEW-1, NEW-3. Decision 16 (status copies). Decision 19 (`user.disable` removed). |
| Identity | Slice 4: NEW-2, AC-05 part 2. Decision 4 (fixed renewal window). Decision 15 (SIGTERM, drain with a time limit, log an `accept` error and continue). |
| Web proxy and browser | Slice 6: WP-03, WP-08. Decision 5 (reload once when a script chunk fails to load). |
| CLI and build | Slice 2: AC-07, DT-07, DT-04, AC-02. Slice 6: AC-02, AC-01. Decision 6 (SQL analysis is a warning, one walk; `wamn-7aijv` goes with it). Decision 7 (a skipped build checks its stored digests). |
| Deploy worker | Decision 13: the worker checks again that only the platform ingress component imports `wamn:operation`. The accepted risk goes in the threat model. |
| Docs and charts | Slice 1: AC-06. Slice 2: NEW-4. |
| Several places | Decision 22 (the smaller rulings), except DES-21, the CDC placeholder. DES-21 changes the event format and goes with decisions 17 and 18 in group G. |
| Authority, carried in from T16 | Three entries are read first, then each is fixed, shown already fixed, or accepted by the owner: logins of an inactive org at the Pooler (`deploy/sql/system-pooler-auth.sql::lookup_login`); the worker's rights on org memberships (`deploy/sql/apply-grants.sql`, still granted, F); deactivation stops compute (owner ruling 2026-11-27); with it, the reader that keeps running after a plain delete (group A). Their old descriptions do not show a present fault (NV). Authored roles after loss of access (`wamn-3r37t.6`, external audit R1, owner decision 2026-12-19): `identity.advance_project_authority` records the authority version at which a user last had no access to each project environment (`identity.project_access_loss`). Principal and environment status changes go through that function too. The snapshot carries that version, and the project copy removes the user's role assignments when access was lost after the version it applied before. This also holds when the project database missed the revoke and the user has access again. With no applied version stored, a user who still has access keeps the authored roles. A user without access is disabled and loses all roles, as always. |

Spot checks on main, to show this group is still open: the wait is still called (F, `services/host/src/host.rs`, `WorkloadDrain::wait_for_operator_stops`). The `user.disable` route is still declared (F, `crates/routes/src/host_route.rs`). The `mgmt` origin is built (decision 21, done at `b9b103cd5`). No `local_only` field and no `write_claim` name exist (F, searched `crates`, `services`, `deploy`). No chunk reload code and no SIGTERM handling in the identity service were found (I, by search). The other entries were not checked one by one for this section (NV).

**Owner rulings and follow-up work (2026-12-13).**

- The owner accepted the worker's `UPDATE (active)` grant for row locks on org memberships. See the [threat model](review-restructure.md#5-threat-model).
- Inactive org logins at the Pooler need no separate change. Epic `wamn-s5pox` covers this entry. The org control pod stays.
- Deactivation stops compute (`wamn-s5pox`). Env and org deactivation take hosts, workloads and CDC readers to zero. Project deactivation stops the workloads and the reader of one project and leaves other projects active (epic `wamn-cfykv`, merged on 2026-12-29). A plain project delete also stops the reader. Activation or a later apply resumes capture at the stored position. See [T16](review-restructure.md#t16-before-any-real-customer).

### C. Ruled work that is not built yet

| Decision or finding | The open point |
| --- | --- |
| 1, host shutdown and two hosts | The cluster test, and the three points ruled on its result. Beads `wamn-5irew`, `wamn-in5yf`, `wamn-0vdmr` and `wamn-ma497` describe the same handover. `wamn-ma497` merged on 2026-12-29, and its open point about event messages is `wamn-12e7l`. The acceptance branch already changes it (`838c9f3ca`, `ed2385a2f`). Check each bead against A1's result before any new work (I). |
| 14, forged OAuth callback | Part 1 is built (epic `wamn-1yvn7`). The console finishes sign-in without a separate cookie or signed state. The `console` browser journey covers this flow. It passed on kind on 2026-12-31, and `smoke` passed there on the same day. No run on GCP and no real outside provider yet. |
| 21, what `mgmt` carries | Done on main at `b9b103cd5`. |
| 23, control assumes one pod | Control is read and corrected for two pods (`wamn-der5n.39`, 2027-01-01). The kind run with two control pods passed on the same day. A read of the web proxy is open. |
| 24, `apps/` folder, integration catalog | Nothing open. A build. Durable integration state (24.3) moved to group G. |
| 26, configuration without a build | Nothing open. A build. |
| RET-01, stream retention | Not an owner decision. Document the limit and measure it, as 27.2 says. |

### D. Logging and connections

Decisions 8 and 24.4 cover deliverables 1 to 4 in the action list under "Connections and logging: primary work". See 8.6 for progress on shared emission. Group G owns the workflow calls in deliverable 5. Its operational docs stay here.

### E. Cloud and production (carried in: Epic 7, `wamn-der5n`)

**Owner decision, 2026-12-29** (`wamn-rjxc3`). [T6 and T7](review-restructure.md#t6-system-database-and-key-custody) replace the open grant options and the earlier kind restriction.

- Start databases from archives after database or Kubernetes cluster loss. Recovery excludes loss of a Google region.
- Each environment has one bucket and one database service account for all its project databases.
- The system database has a separate bucket and account. Its restore ends all sign-in sessions.
- Each environment has its own encryption key. Identity has a separate key.
- No WAMN account can change bucket settings. Environment accounts have no bucket administration rights.
- Keep deleted objects recoverable for 30 days.
- With a destination, production defaults to daily backups with 14 days of retention. Elsewhere, enable backups explicitly.

This is the repository plan's Epic 7. It was the open epic when the benchmarks began. After the GKE check on 2027-01-01, 21 of its 38 direct beads were closed and 17 were open. Seven of the open beads are faults of that check and moved to `wamn-der5n.39`. Entries marked "no cluster" can be built and checked on kind.

Part 1 of the Google Cloud preparation (`wamn-der5n.29`) is merged. It contains code only.
These checks passed on kind with three system database instances:

- a fresh install and `smoke`
- `system_failover`, after the fix of `wamn-rnp3y`
- the change from one to three instances
- `system_restore`

Part 2, the check on GKE (`wamn-der5n.30`), ran on 2027-01-01 with five `e2-standard-2` nodes and no separate node pools.
The cluster is deleted again.

Shown on GKE:

- The deploy commands make the keys, buckets and access. A second run of the commands changes no Google resource.
- Backups of both databases go to separate buckets. Each database account reads only its own bucket.
- The edge policies hold with Dataplane V2. The load balancer reaches the edge, and a pod in the cluster does not.
- Three tests cut the power of one node. No confirmed write was lost. [Times](../operations/deployment.md#deployment)
- A deleted project database and a lost cluster came back from the archives and the KMS keys. [Times and lost writes](../operations/backup-and-recovery.md#rebuild-in-dependency-order)

- The identity key table opened after the restore of the lost cluster, with its key in Cloud KMS. This key outlived the cluster.

The check found faults. Epic `wamn-der5n.39` corrects them in code. The corrections ran on kind on 2027-01-01, but not on GKE:

- Identity stayed not ready after the loss of the primary (`wamn-der5n.33`), and control then refused calls (`wamn-der5n.34`).
- `wamn org create` failed during the restore of a lost cluster if a project was active (`wamn-der5n.38`).
- Failover waited for the single pods of the operator (`wamn-der5n.35`) and of the backup plugin (`wamn-der5n.36`).
- Smaller faults: `wamn-der5n.32` and `wamn-der5n.37`.

Open after the check:

- `wamn org create` restarts control on each repeat (`wamn-der5n.31`).
- The public address answers before a cluster restore is complete (`wamn-der5n.39.1`).
- After the loss of a cluster, each application must be deployed again by hand (`wamn-der5n.39.2`).
- Not checked: node pools for node roles, the loss of a region, and host use of Cloud KMS with one OAuth connection (`wamn-dx5sl`).

| Work | Source | State |
| --- | --- | --- |
| A new GKE cluster, created with Dataplane V2 so it enforces NetworkPolicy from the start | T16 | Checked on 2027-01-01 (`wamn-der5n.30`). The cluster is deleted again. |
| System database backup and recovery | T6 | See [backup and recovery](../operations/backup-and-recovery.md) and `wamn-rjxc3`. |
| The key table encrypted under a cloud KMS key that outlives the cluster | T6 | Shown on GKE on 2027-01-01 by the restore of the lost cluster (`wamn-der5n.30.5`). |
| Environment backup access through Workload Identity | T7, `wamn-der5n.16`, `wamn-rpneb` | Checked on GKE on 2027-01-01 (`wamn-der5n.30.3`, `wamn-der5n.30.5`). |
| An Artifact Registry repository per org, its publish identity and the 15-minute push token | T8; `wamn-der5n.15` | Built on branch `org-registry`. The token exchange did not run on GKE yet. |
| Deploy accounts for build servers. A deploy account belongs to one project and lists the environments that it can deploy to. It can publish, deploy, roll back and read status. | Owner decision 2027-01-02; `wamn-der5n.46` | Not started. It needs its own design. The build server identifies itself with the identity token of its CI system. wamn compares the token with trust conditions for each environment and returns a wamn token of about 15 minutes. No secret is stored. A deploy key can be added later. |
| Web client files with a wamn login. An upload needs write access to one bucket for all orgs, and only an org admin can set a new client version. | Owner decision 2027-01-02; `wamn-der5n.47` | Not started. It needs its own design and comes after the deploy accounts. A deploy account must be able to release a screen version. |
| Immutable tags on the platform repository `wamn`, and a read of each repository's retention policy | Decision 9; Action list; `wamn-8aaue` | Ruled. The build cache needs its own repository first. |
| A certificate and DNS records per org | T16; `wamn-der5n.17` | Merged. `wamn org create` makes them. Checked against org `dkk` on Google Cloud on 2027-01-01, without a cluster. A completely new org on GKE is open (`wamn-der5n.44`). |
| A certificate, a map entry and DNS for `mgmt.<org>.<domain>` per org, and the new OAuth callback address at each provider | Decision 21; `wamn-wv5ja` | Merged: the wildcard certificate and the wildcard record of the org cover this address. Org `dkk` has no OAuth connection, and a new org needs no callback change. |
| Edge NetworkPolicy and egress policy on GCP | T16, `wamn-der5n.12` | Checked on GKE on 2027-01-01 (`wamn-der5n.30.3`). |
| Host egress to a file store on GCP | `wamn-1f445` | Open. |
| The mail links per org | `wamn-der5n.22`, `wamn-owlc2` | Merged on 2026-12-29 (`wamn-fmmrt`). The links of invitation and reset mails use `https://<org>.<platformDomain>` (`services/identity-service/src/mail.rs`). `identity.inviteUrl` is removed. In one kind journey, identity started with the new settings from the chart, and the setup used the invitation link from the mail. Not run on GCP. |
| Prior-release upgrade test | DEP-03, 27.4; `wamn-der5n.28` | Missing. Built at the first production install, when the migrations freeze (owner decision 2026-12-19). |
| Durable traces and the trace sampler | T16 | Open. Decision 8 covers logs, not traces. |
| Host KMS use on GKE shown with one OAuth connection | `wamn-dx5sl` | Open. |
| NATS on GKE: timings measured again; three members ready after a node pool restore; whether the store can grow by a reload | `wamn-der5n.11`, `wamn-jmxbl`; T16 | Open. |
| Smaller Epic 7 beads | `wamn-der5n.1`, `.2`, `.10`, `.14`, `.25` | Open, P3 and P2. |
| The inventory application deployed on GKE again | Owner ruling 2026-12-07 | It ran on the deleted cluster. |
| A PriorityClass for production | T16 | Deferred by ruling until a deployed product. |

### F. Product (carried in)

| Work | Source | State |
| --- | --- | --- |
| Application role editor in the platform UI (roles, permissions, role grants) | `wamn-szika`, P1 | Open. No role screen files under `apps/platform_ui/src` (I, by file name). |
| Inventory containment overlay | `docs/plan/inv-app-containment.md` | Not built. No package under `apps/` (F). It needs an overlay route to replace the same route of its base (owner ruling 2026-11-27); whether that is built is NV. |
| Inventory client follow-ups | `wamn-reuv3`, `wamn-ypi2j`, `wamn-mliel`, `wamn-ryze9`, `wamn-grcxv` (an owner question) | Open. |
| `env apply` publishes the web client version | `wamn-vux3x`, `wamn-uuoc0` | Merged on 2026-12-30. The project chart publishes the client versions of a project in one Service, and an app deploy or rollback keeps them ([web client files](../operations/deployment.md#web-client-files)). The same branch makes the CLI and the console read a Job status again after a lost read. One kind journey passed, `smoke`. Not run on GCP. |
| The example application uses a connection | Owner direction 2026-10-31 | Not started. `apps/wamn_inventory/wamn.k` declares none (F). |
| Inventory application leftovers | `wamn-q4i6i.22` to `.27` | Open, P3. |
| Environment and project activation and deactivation routes return compute Jobs. The CLI and platform UI wait for them. | Owner ruling 2026-12-14, `wamn-5ekrd` | Merged on 2026-12-29 (epic `wamn-cfykv`: `wamn-cfykv.1`, `wamn-sl4zc`, `wamn-mbdzv`, `wamn-028kp`, `wamn-cfykv.2`, `wamn-cfykv.3`). One kind journey passed, `project_deactivation_refuses_access_and_preserves_its_sibling`. Not run on GCP. |
| Connection screens in the console, with the OAuth sign-in of decision 14 | Owner decision 2026-12-30, decision 14, `wamn-wnwmx` | Part 1 merged on 2026-12-31 (epic `wamn-1yvn7`). Users can list connections, view details and events, test, deactivate and start or finish authorization. Part 1 includes the `console` browser journey. It passed on kind on 2026-12-31, and `smoke` passed there on the same day. Part 2 (`wamn-951lc`) merged on 2026-12-31 (epic `wamn-td5px`). The forms let users create, edit or activate a connection, replace its credential or copy its parameters. The extended `console` journey passed on kind on 2026-12-31. No run on GCP and no real outside provider yet. |

Closed, for the record: the inventory application (`wamn-q4i6i`), both parts of its web client, the issue tracker MVP (`wamn-xfq4y`) and the object store on kind (`wamn-mvndj`).

### G. Workflows, last

Epic 8 covers the remaining work in W1 to W13, the workflow calls to the shared logger (decision 8, deliverable 5), durable integration state (decision 24.3), `wamn-6n6uf` and `wamn-gdex`.
Decisions 17 and 18, including DES-21, merged on 2026-12-23.
Decision 25 Part 1 merged on 2026-12-24: Data change handlers and the redelivery limit (`wamn-j9zch`). Part 2, Topic, merged on 2026-12-25 (`wamn-u2qhh`). Edge step 3, topic messages from an edge device, merged on 2026-12-26 (`wamn-ycil1`).

Four fixes after edge step 3 merged on 2026-12-27 (`wamn-td0qk`):

- The edge status shows why stored topic messages wait (`wamn-8orap`).
- The serial reader sets the capture time of a frame when it reads the frame, and a bounded queue holds the waiting frames (`wamn-s097f`).
- An overlay can add only an event handler without SQL (`wamn-2aw70`).
- `wamn-identity` alone defines the NATS permissions of a device login (`wamn-fef01`).

Three edge fixes merged on 2026-12-28. The running edge accepts `requests` (`wamn-ai73r`), stored messages keep their original subject (`wamn-bmtuk`) and the edge names its socket after the store file (`wamn-5n8z7`). `wamn-35p11` closed without code.

Part 1 of the screens that update from Data change and topics merged on 2026-12-27 (`wamn-k42s9`).
Section 29 records what is built.
Part 2, topics on screens, merged on 2026-12-27 (`wamn-k42s9.7`).

An event handler gets its transaction in the same way as a command. This merged on 2026-12-27 (`wamn-ozpbp`).
Section 25 records the rule.

### H. Cleanup and records

| Work | State |
| --- | --- |
| Close the beads of ended benchmark work without building them: `wamn-3sm0g.4`, `wamn-n4djy`, `wamn-nyxyq`, `wamn-hf2pd`. | Closed 2026-12-23 as cancelled. The benchmarks ended and the cluster is gone. `wamn-n4djy`, `wamn-nyxyq` and `wamn-hf2pd` were already closed as done, and a note records the decision. `wamn-226u4` (reader speed) is P3 and waits for the next GKE benchmark. `wamn-jmxbl` is a NATS readiness fault, not a rerun; it stays open under group E. |
| Close the reader beads whose mechanism was removed in Part 4: `wamn-v6ybm`, `wamn-mesgc`, `wamn-xmzsc`, `wamn-8cqa6`. | Closed 2026-12-23. The removal commit is `7333561ff` (F): no stop marker, no duplicate checks, no writer claim. `wamn-8cqa6` closes as the documented contract: at least once, no order, duplicates of any age. |
| Four epics from before the restructure: `wamn-eulfr`, `wamn-twc6y`, `wamn-ywb0`, `wamn-s43x`. | `wamn-eulfr` and `wamn-twc6y` closed on 2027-01-02 by owner decision. `wamn-eulfr.39` stays open without the parent. For the other two, the owner says close or keep. |
| The repository plan's "epic not set" entries in T16: reserved table names, late NATS resolver writes, journey observer key, guest pins in root checks, runtime operator start order. The three authority entries are in group B. | Open. Each is filed as a bead if it is not one. |
| Toolchain and lint beads: `wamn-dkh2e` (the pin is already 1.100.1, F), `wamn-nmy6e`, `wamn-m4mga`, `wamn-5soii`, `wamn-2z0am`. | Open. |
| SQL against one schema is written in several crates (`wamn-j5qhw`). | Open. An accidental complexity finding; no restructure is ruled. |

### What the owner still has to say

1. The order of groups B to H. The order above follows the stated priorities. D is placed before E because E needs a cluster.
2. When a new GKE cluster may be created. Group E stays shut until then, except its "no cluster" entries.
3. The open points in group C.
4. Close or keep the four old epics in group H.

## How this was checked

**F** means read in source/official documentation; **I** means inference; **NV** means not verified. A report is evidence of its documented observations, not an independent replay of the run. Rulings and recommendations describe intended behavior separately from implementation.

| Evidence coverage | Pinned revision / boundary |
| --- | --- |
| Earlier slices and logging (`L`, `C`, `R`) | WAMN `7a44f4e2f937d10526b5b712bf4fa00b2ece5aee`; wasmCloud `d3c15be871f65b82a60cd33ba80aa7d450fa7dc7`. Earlier audit history used `f1ab9363` / `8a8a95d0`. Slices 1–7 were not re-reviewed in full in this amendment. |
| Original configuration sources (`Q`) | `af783989372519ce75138da03ea74050ec2f1575`; current database/rollout paths rechecked under `E2`. |
| Historical CDC/deployment evidence (`D`, `U`) | Original `26ed2df95808dcc53140d1fe143427d7fb3ac495`; merged fixes at `fa67f13c1706eadbeb819b1e0f601be0316e0cdb`. These still support original findings and separate format work; resolved narratives are removed. |
| Current main (`T`, `E2`–`E4`) | `4a791065669149ced1affb74073c914de40e82da`: configuration, publication/classification, retention, apply/retry and test definitions. |
| Current acceptance branch (`E1`) | `feacb641d2030c9ce7ad9809f017cf591f19dd88`: includes main and PG19 source preparation. Committed build/unit/describe reports do not prove deployed acceptance. |
| Bench report (`E5`) | `inv-bench` at `b077876024e1bc52c001ac56a5009d28fbcf7bf4`: Run 14 describes older platform 0.1.158. Its original temporary logs/readback were unavailable; do not label historical failures as reproduced on main. |

Method: trace callers, SQL/chart definitions, change history and relevant test assertions; use official dependency sources for mechanisms. This amendment also checked PostgreSQL 19 setting semantics and NATS retention. One evidence index below preserves pinned links. No build, live test, cluster/load run, bead mutation or implementation handoff was performed. Proposed logging/collector boundaries remain unqualified until implemented and tested.

## Rulings this review rests on

| Ruling | State on main |
| --- | --- |
| The host stops in the stock order, with no wait for operator stops (2026-12-04). | The order is built. The wait is still there. See decision 1. |
| Two hosts per environment, the application on every host through `WorkloadDaemonSet`, pending a cluster test (2026-12-04). | `WorkloadDaemonSet`, per-copy release checks and a `host_pods` setting are built; default 1. The cluster test is still pending. See decision 1. |
| Admin routes move to `mgmt.<org>.<domain>` (2026-12-04). | Done at `b9b103cd5`. `log.read` is served on that origin. See decision 21. |
| Data change redelivery (decision 25). | Merged 2026-12-24 (`wamn-j9zch`). |
| Never assume one pod. More than one pod is possible, never required. | Host, web proxy and control counts are settings. See decision 23. |
| App SQL is trusted inside its own project database (2026-12-10). | Built. No check after each statement and no transaction id test (F, `operation_sql/identity.rs::finish_guest_transaction`). |
| Caller identity becomes transaction settings; `platform.tx_identity` goes (2026-12-10). | Built. Five transaction settings; the table is dropped (F, `deploy/sql/record-history.sql`). |
| An app reads platform tables and writes platform data through narrow platform functions (2026-12-10). | Built for write claims under the old `write_log` name. See decisions 13 and 24.5. |
| One diagnostic interface and archive for applications, workflows and connections (2026-12-11). | Planned here. No SQL per-call connection-log tables. Durable state remains separate. |
| Operational configuration changes must not require rebuilding or republishing product artifacts (2026-12-11). | Some platform/env/edge settings already follow this rule; coverage, propagation and configuration identity remain incomplete. Decision 26 proposes the implementation boundary. |
| CDC ordering guarantees are dropped for now; Part 4 keeps one per-message path and removes atomic batches, writer claims and restart-history verification (owner clarification, 2026-12-12). | Implemented in source at `fa67f13c1`; runtime acceptance remains pending. See section 27. [U1] [U2] |
| A table is captured only when it is listed, platform tables included; the publication itself lists the captured tables; no exception list (2026-12-12, evening). Model capture is fixed at creation; capture lasts for the project. | Built on main at `34cf410d9`. The window between table creation and the publication update was tested and is left as a stated rule. See 27.3. |
| Slot allowance is `max(1 GiB, volume / 16)`, with no stored earlier value. | Formula exists on current main. The superseded monotonic-history proposal is removed. [T3] |
| PostgreSQL 19 first; no publication logic for PostgreSQL 18; run once and report faults. | PG19 source preparation is in acceptance, not main; the run is in flight. The order is in "Plan of work", group A. Decision 26 does not start under it. [E1] |
| Platform-table capture uses an explicit list, initially empty (24.6). | Confirmed by the owner on 2026-12-12 ("what if i want platform.users cdc?"). The proposal "never capture platform tables" is withdrawn. |

## Slice 1: runtime, wasmCloud and Kubernetes

The host shutdown on main (F, `services/host/src/host.rs::stop_combined_after`, `services/host/src/host/commands.rs::WorkloadDrain`):

1. On SIGTERM the host reports not ready and refuses new workload starts and new workflow commits.
2. It keeps serving HTTP for the drain delay.
3. It stops HTTP admission and waits for open connections.
4. It waits for admitted workflow commits.
5. It stops workloads locally, then waits for the operator to send a stop for each one.
6. It shuts down control and the native host.

Each step has its own deadline inside the drain bound.

| ID | Finding and concrete case | Evidence | Severity | Fix |
| --- | --- | --- | --- | --- |
| PC-01 | The host still waits for operator stops (step 5). With `hostNamespaces` empty a stop may never come. The step then times out and the host exits with an error. HTTP is already closed, so traffic is not affected. | `commands.rs::WorkloadDrain::wait_for_operator_stops` (F) | Low | Delete the wait. Ruled 2026-12-04. Not built. |
| PC-02 | The application is a `WorkloadDaemonSet` with one instance on each host; `host_pods` defaults to 1. A sole host has no alternative during failure or replacement. Graceful shutdown serves/drains requests within its bound; it does not invariably cut them. | `deploy/charts/app/templates/workloads.yaml`, `services/host/src/host.rs`, env schema (F) | High availability risk with one host | Decision 1; rollout interruption remains unmeasured. |
| PC-04 | Done on main. The commit and rollback batches end the transaction and reset the session with no transaction id test. An early guest `COMMIT` on a write is still refused: the commit batch calls `platform.require_caller()`, and the caller settings end with the transaction. | `operation_sql/identity.rs::finish_guest_transaction`, `operation_sql/write_log.rs`, `deploy/sql/project/0002_write_log_functions.sql` (F) | None | None. Built. |
| AC-02 | A `drain_bound_seconds` of 1 to 17 passes the schema, the Rust check and the SQL check, then fails the env chart render during apply. The chart needs the drain delay plus 13. | `crates/env/env.schema.json`, `crates/env/src/env/document/plan.rs::require_settings`, `deploy/charts/env/templates/host.yaml` (F) | Low | None. Known issue, ruled 2026-12-10: no minimum is added. The chart refuses the value during apply with a clear message. |
| K8s-Prod | System database recovery requires a configured destination and a usable archive. | `deploy/charts/infrastructure/templates/system-database.yaml` | High | Verify recovery under group E. |
| NEW-1 | Mostly fixed on main. What remains: connects are refused from the end of the drain delay (5 s by default) until the stopped host's address is removed, about 30 s later (I; the operator's side is NV). | `host.rs::stop_combined_after`, `deploy/charts/env/values.yaml` (F) | Medium with two hosts | Decision 1's cluster test. |
| V-1 | Bounded on main. A client that holds a connection delays the later steps until the HTTP deadline, and the host then exits with an error. | `host.rs::drain_ingress` (F) | Low | None. |
| V-2 | A draining host refuses new starts while the operator may still choose it (the operator's side is NV). A placement is delayed during a drain when there are two or more hosts (I). | `commands.rs::WorkloadDrain::start` (F) | Low | None. An earlier version said this goes away. It does not. |
| AC-04 | A second `bindgen!` block, chosen by a feature. Style. | `crates/plugin/src/lib.rs` (F) | Nit | Make the feature unconditional. |
| AC-06 | The values schema allows an empty `-host-namespaces=` flag. | `deploy/charts/platform/values.schema.json` (F) | Nit | Delete the flag. |

- **Also in K8s-Prod:** NATS runs three members, and `env create` runs on GCP. Both are built. Still holds: endpoints go empty in a NATS outage longer than about 30 s (I), and the env chart README is stale (which line: NV). Not taken: a stream upgrade step and CRD upgrade automation. Both break the greenfield rule.
- **No change:** AC-03 (one match branch lists 59 operations the host route refuses; style), AC-07 (`pg_walstream` stays pinned to wamn's copy, ruled 2026-11-20).
- **No evidence:** PC-03, AC-01, AC-05.

## Slice 2: developer tooling and build pipeline

| ID | Finding and concrete case | Evidence | Severity | Fix |
| --- | --- | --- | --- | --- |
| AC-07 | An operation group named `dist`: the snapshot copies its SQL but the cache key ignores it. An edit gives a cache hit and the old SQL is published (I). | `crates/codegen/src/build.rs::source_paths`, `crates/build/src/inputs.rs::hash_tree`, `crates/build-output/src/output.rs::is_input_path` (F) | Medium | One exclusion rule for the snapshot, the key and the watcher. One test. |
| V-1 | A changes statement on one view with a subquery on another table inside `JSON_ARRAY(...)` passes the one-view check. Changes to that other table then send no change event (I). This is the only wrong result at run time in the SQL analysis group. | `crates/codegen/src/changes.rs::changes_select` (F) | Medium | Decision 6. |
| AC-08, NEW-1, NEW-2 | Build time only. A subquery inside a JSON constructor, `VALUES`, `RETURNING`, `LIMIT`, `FILTER` or `OVER` skips the relation check. A reused alias or `TABLESAMPLE` on the only table makes the build refuse valid SQL. App SQL is trusted, so this is developer help. | `crates/codegen/src/sql_analysis.rs::analyze`, `crates/codegen/src/generate/validation.rs::derive_relations` (F) | Low | Decision 6. |
| NEW-3 | Four parse-tree walks with different coverage cause the rows above. `validate_returning` already walks the full tree. `target_calls` reads a view's projection only, by design. | `sql_analysis.rs::nodes`, `catalog.rs::target_calls`, `build.rs::validate_returning`, `changes.rs::changes_select` (F) | Low | Decision 6. |
| DT-05 | Edit a `.wasm` under `target/wamn/<package>/`: the build succeeds, publish refuses, and a rebuild does not repair it. | `crates/build/src/lib.rs::build_with_inputs`, `crates/build-output/src/fingerprint.rs::read` (F) | Low | Decision 7. |
| DT-08 | Logging is admitted but application workloads do not bind it. Cluster and edge stdio/logging setup differs. Pinned runtime hooks can support host-owned P2/P3 capture, but the unified adapter is unbuilt. | Host/edge setup, workload chart and pinned wasmCloud runtime (F); decision 8 sources | Medium | Decision 8, shared with connections and workflows. |
| DT-06 | Two first publishes of one tag, on a registry that allows tag updates: the second one's append check runs against the old migrations. Deploy then refuses. No data is wrong. | `crates/release/src/release_package.rs::push_package` (F) | Low | Decision 9. |
| DT-07 | `source_dependencies` runs `cargo metadata --offline` without `--locked`, twice. Cargo may rewrite the lock file, so later `--locked` checks pass. | `crates/build/src/lib.rs::source_dependencies` (F), Cargo documentation | Low | Add `--locked` there only. The test fixtures need lock files. One test. |
| DT-04 | The CLI `request_id` is clock nanoseconds and is the default write idempotency key. Two calls in the same nanosecond share a key. Very unlikely. | `services/cli/src/route_request.rs` (F) | Low | Use `uuid`. It is a workspace dependency; add it to `services/cli`. |
| AC-02 | No composition test covers SQL statement imports. A test gap. | `composer.rs::statement_import` (F) | Low | One composition test. |
| NEW-4 | `docs/operations/gcp.md` names a `releases` repository that nothing uses. | `docs/operations/gcp.md` (F) | Nit | Remove it. |

- **No change:** DT-01, DT-02 (`wamn web` and `wamn dev` are built on Linux only), DT-03, AC-01, AC-04, AC-05.
- **Done on main:** AC-06. Solid 2.0.4 is pinned.
- **No evidence:** AC-03.

## Slice 3: data access, overlays and access boundaries

| ID | Finding and concrete case | Evidence | Severity | Fix |
| --- | --- | --- | --- | --- |
| DS-09 | A key `%` is stored as `%25`. `list()` returns `%25`. `get("%25")` then looks for `%2525`: it misses, or it reads the object whose key really is `%25`. `clear()` reports success and leaves the object. Non-ASCII keys fail the same way. | `crates/storage/src/store.rs::ObjectPath::new`, `crates/blobstore/src/store.rs::ContainerObjects::list`, `object_store` 0.14.2 (F) | Medium | Decision 10. |
| DS-03 | The project database is down, or a secret cannot be read. A webhook with a valid signature gets an empty 401, and nothing is logged. | `crates/authentication/src/route_authentication.rs::authenticate_signature` (F) | Medium | A logged 503 for read and decrypt failures. Keep 401 for a missing or inactive credential. |
| DS-01 | Two tokens with an unknown key id arrive 0.5 s apart. The first gets 401. The second hits the fetch rate limit and gets 503. | `crates/authentication/src/access_token.rs::keys_for` (F) | Low | Answer 401 when the fetch is rate-limited and the cached keys are fresh. |
| DS-04 | A request with no credential makes the host read up to the body limit before it answers 401. | `apps/guests/ingress/src/lib.rs::try_handle`, `crates/http/src/native_routes.rs::respond` (F) | Low | Decision 11. |
| DS-05 | A POST of `{"x":1}` to a non-file application host route gets 503 `execution-failed`, so the client retries its own mistake. | `crates/app/src/native_routes.rs::parse_route`, `http_result` (F) | Low | Decision 12. |
| V-2 | One undecodable header value is accepted by the ingress guest, dropped by native routes, ignored by the workflow path and refused with 400 by the file route. | `guest.rs`, `native_routes.rs`, `workflow/request.rs`, `file_route.rs` (F) | Low | Ruled 2026-12-05: one rule for all four. Refuse with 400 and name the header. One shared check, the one `HeaderValue::to_str` applies. |
| NEW-1 | Narrowed on main. The app role has no right on `platform.write_log`, so a direct `DELETE` is refused. It can still call the five write log functions for any operation and key. `platform.release_write_log` deletes only a claim that has no result. This is inside trusted app SQL. | `deploy/sql/project-grants.sql`, `deploy/sql/project/0002_write_log_functions.sql` (F) | Low | Decision 13. |
| V-1 | `validate_app_member` runs only when the CLI pushes a package. A package pushed another way skips it. The effect at run time is NV. | `crates/release/src/component_admission.rs::admit` (F) | Low | Decision 13. |
| DS-07 | Done on main. A read takes no transaction id: the begin batch sets the caller as transaction settings and writes no row. | `crates/postgres/src/transaction_identity.rs::caller_settings_sql`; no `pg_current_xact_id` in `crates/plugin/src/operation_sql` or `crates/postgres/src` (F) | Low | None. Built. |
| AC-03 | HTTP requests and platform logins bind the role as empty text. Workflows bind the active role. Row rules test only that `current_role()` is not NULL. Nothing is wrong today. | `crates/plugin/src/operation.rs`, `deploy/sql/record-history.sql::current_identity`, `deploy/sql/project/0001_initial.sql` (F) | Low | Ruled: on HTTP, `current_role()` is the caller's active role. See the note below. |

- **AC-03 and the caller settings.** `wamn_authority.current_role()` decides "no caller" on the principal setting, not on the role (F, `deploy/sql/record-history.sql`). So a caller with an empty role still passes the row rules (I). The ruling itself is not built: the HTTP path still sets no role (F, `crates/plugin/src/operation.rs`).
- **Not a defect any more:** DS-08. On main a guest SQL error keeps the connection: the host rolls back, resets it and returns it to the pool. Lost, fatal and stale-statement errors drop it (F, `crates/plugin/src/operation_sql/query.rs::open_stream`).
- **No change:** DS-02 (accepted by ruling 2026-11-29), AC-02.
- **No evidence:** DS-06, AC-01.

## Slice 4: control, identity and outbound connections

The December 11 pass corrects the OAuth logging claim and the writer-timeout wording below. Performance impact remains unmeasured.

| ID | Finding and concrete case | Evidence | Severity | Fix |
| --- | --- | --- | --- | --- |
| CI-06, AC-03 | Signing runs before the header checks. Case 1: a header value with byte 0xFF on an `aws_sigv4` connection makes the signer panic. Case 2: `x-a: 1` and `x-a: 2` are signed as "1,2" and only "2" is sent, so the server refuses. | `crates/http/src/authentication.rs::headers`, `object_store` `aws/credential.rs::canonicalize_headers` (F) | Medium | Check the limits and the text before signing. Use `append`. Whether the panic can stop the host process is NV. |
| CP-02 | A fabricated callback state for a real project/environment causes system queries, Kubernetes reads and a project-DB connect before state lookup. Under a burst these consume shared HTTP/DB capacity (I); actual saturation was not measured. | `control_route/oauth_callback.rs::response`, `project_login.rs::ProjectLogins` (F) | Medium | Decision 14. |
| CI-08 | Identity runs as process 1 and registers only `ctrl_c`, with no SIGTERM drain. It can remain until Kubernetes' grace period expires, cutting requests still open then (I); the exact container shutdown sequence/timing was not executed. | `services/identity-service/src/cli.rs::run_server` and pod configuration (F); PID-namespace/lifecycle behavior (I) | Medium | Decision 15. Validate with a container shutdown check. |
| V-1 | One `accept` error, such as no free file descriptors, ends the identity process. | `services/identity-service/src/lib.rs::serve` (F) | Low to Medium | Decision 15. |
| CP-01 | `set_status` and `connection_test_in` hold the writer across outside I/O. Other writes wait and fail if they cannot acquire it within 5 s; a timeout is conditional on the hold, not inevitable for every concurrent write. | `control_route.rs::set_status`, `connection_test.rs::connection_test_in`, `writer.rs::Writer::lock` (F) | Low | Decision 16; release the writer after the system read in connection testing. |
| CP-03 | After `user.disable`, project copies can remain active until a successful maintenance projection, then cache expiry. The loop ticks at 60 s but is sequential and can fail; that is not a hard revocation bound. | `control_route/users.rs::disable_user`, `retention.rs::identities` (F) | Low | Decision 19. |
| CI-03 | Provider/transport/token errors are erased on refresh and callback paths; the generic `OAuth provider unavailable` error is not itself logged. The refresh warning covers failure to record the failure, not every provider failure. | `crates/http/src/oauth.rs::Request::exchange`, `crates/connection/src/project_connections/oauth.rs::fetch_and_encrypt`, control callback response (F) | Low | Emit non-secret status/OAuth code/transport category where first known, through the common logger. No token bodies or credentials. |
| AC-05 | (1) The key service status is not logged. (2) On kind, a restarted identity container finds the local mail file and fails to start (I). | `crates/key/src/lib.rs::Kms::request`, `mail.rs::Mailer::new` (F) | Low | Log the status. Open the file with append. |
| NEW-3 | A crafted callback link shows caller-chosen plain text on the org's control address. Escaped, no script. | `oauth_authorization.rs::Authorization::callback` (F) | Low | Fixed text when no pending state matched. Decision 14 refuses a forged `state` earlier. |
| CI-07 | The transport docs describe pooling that is turned off. | `crates/http/src/transport.rs` (F) | Nit | Delete the text. |
| NEW-1, NEW-2, NEW-4 | A busy writer reports "reconnect control writer". Identity answers 404 on `/healthz`. Expired login rows stay until the next password request. | `writer.rs::Writer::lock`, identity `lib.rs::respond`, `password_login.rs::prune_expired` (F) | Nit | A separate message. Remove `/healthz` from the probe match. |

- **No evidence:** CI-01, CI-02, CI-05, AC-01, AC-02 part 2, AC-04. Efficiency or tidiness only.
- **Ruled anyway:** CI-01 (decision 22).

## Slice 5: files and signing

The edge device rows of this slice are in the edge doc.

| ID | Finding and concrete case | Evidence | Severity | Fix |
| --- | --- | --- | --- | --- |
| EF-07 | Reader A reads the live object: not found. Reader B repairs the file and removes the staged copy. A's staged read is then not found, so A answers 404 for a file that exists. | `crates/blobstore/src/files.rs::FileObjects::get`, `repair` (F) | Low | Repair first, then read live. One test. |
| EF-08 | Unexpose deletes the public object, then its database change rolls back. The row stays public with a URL. A later expose returns that URL with no object behind it. Separately, a failed insert leaves the staged object. | `crates/plugin/src/blobstore/file_route.rs::FileRoutes::put`, `change_exposure` (F) | Low | On an expose of a row that is already public, always copy the object again. Delete the staged object on a confirmed rollback. No background job. |
| EF-10 | The HTTP result path has a byte limit; guest/workflow result signing lacks an equivalent bound. Repeated occurrences each cause catalog/store/HEAD work. | `crates/plugin/src/blobstore/result_signing.rs::OperationHost::sign_result`, `operation.rs` (F) | Low | Deduplicate each file id/lifetime per call and bound distinct files/result size. Deduplication alone does not bound all-distinct inputs. |
| NEW-2 | The same defect as slice 3 DS-09. Also `a//b` and `a/b` select one object (I). | See DS-09 | Medium | Decision 10. |
| NEW-3 | `list-objects` on a very large container holds every name in host memory before it streams. | `crates/blobstore/src/store.rs::ContainerObjects::list` (F) | Low | A byte limit on names. |
| AC-02 | The `@version` strip is written three times locally and once shared. The copies differ only for invalid names (I). | `store.rs::log_operation`, `write_log.rs::log_operation`, `logged.rs::invoke` (F) | Nit | Use `wamn_package::sealed_operation_reference`. |

- **EF-09 corrected:** signing an S3 request for the wrong bucket region is a documented interoperability failure, not merely an unsupported concern. WAMN fixes `us-east-1` today; a real AWS request was not run. Region/addressing parameters remain ruled in decision 22. [C4]
- **AC-03:** public object content-type policy remains ruled in decision 22.
- **Stock blobstore.** Stock wasmCloud v2.14.0 has no GCS backend. It takes credentials from host configuration, which the credential rulings of 2026-10-30 and 2026-11-30 exclude. It does not replace wamn's blobstore code. Not re-read in the re-check.

## Slice 6: web platform and browser runtime

Control route authority is declared in `crates/routes/src/host_route.rs` (F). Derive management routing from that declaration; hard-coded route counts are not the boundary. The three existing member routes remain on application hosts under decision 21.

| ID | Finding and concrete case | Evidence | Severity | Fix |
| --- | --- | --- | --- | --- |
| WP-10 | An org admin opens `/<project>/<app>/` on the org hostname. That page's script posts to `/api/wamn_control/...` on the same origin. The session cookie goes along and becomes the admin's token. | `crates/kubernetes/src/web_release.rs::Discovery::rebuild`, `services/web/src/browser_session.rs::forward`, `services/web/src/lib.rs::upstream_path` (F) | High | Decision 21. |
| WP-02 | Two tabs restored together each renew with the same token R1. The first gets R2. The second finds R1 used, and identity revokes the login. Both tabs are signed out. A wake from sleep does the same. | `web/runtime/src/session.ts::keepSession`, `crates/identity/src/identity/password_login.rs::authenticate_renewal` (F) | High | Decision 4. |
| WP-03 | Start: the pod is ready while routed requests get 503. Health is on its own port and answers 200 whether or not the routes are loaded. Stop: SIGTERM is handled, but every open connection is cut at once. | `services/web/src/lib.rs::respond`, `serve_health`, `run` (F) | Medium at start, Low at stop | Health answers 503 while the routes load. Drain open connections with a time limit. One test. |
| V-1 | `POST https://<org>.<domain>/api/internal/first-owner` with any Bearer token makes control call the Kubernetes TokenReview API and answer 403. It cannot create an owner. | `services/web/src/lib.rs::upstream_path`, `services/control/src/host_route.rs::HostRouteDelivery::http`, `first_owner.rs::respond` (F) | Low | The `/api` alias goes (decision 21). |
| WP-05 | A user on a page loaded before a release opens admin. The old script chunk answers 404 and the page fails. | `services/web/src/lib.rs::Web::answer`, Vite docs "Load error handling" (F) | Low | Decision 5. |
| WP-08 | The console link for an environment named `envs` answers 400. | `apps/platform_ui/src/address.ts::envSegment`, `Web::answer` (F) | Low | Limit the `%` refusal to pinned and static paths, or change the console route. |
| NEW-1 | Identity ignores SIGTERM. Same as slice 4 CI-08. | `services/identity-service/src/cli.rs::run_server` (F) | Low | Decision 15. |
| WP-01 | An unlisted `/password/*` path reaches identity and gets 404. Harmless. | `services/web/src/lib.rs::proxy_upstream` (F) | Low | Ruled: refuse at the proxy (decision 22). |
| AC-02 | A repeated platform UI publish pulls the archive before it checks that the release exists. | `crates/release/src/web_artifact/upload.rs::upload_platform_ui_to_store` (F) | Nit | Check first. |
| AC-01 | `@wfe/sync` is in the workspace and unused. The December 11 checkout has the submodule initialized; missing clone contents are no longer the evidence. | `pnpm-workspace.yaml` (F) | Nit | Remove the unused workspace/build dependency. |

- **No change:** WP-06, WP-07 (five small points, each Low), WP-09 (withdrawn by the audit).
- **No evidence:** WP-04. Ruled in decision 22.

## Slice 7: workflows, topics and CDC

CDC reader/event-format decisions and the diagnostic/state boundary are kept here. Workflow admission, run handling, retry/acknowledgment behavior and the broader workflow design remain incomplete in the workflow document. Moved there on 2026-12-10: NEW-1, V-1, WF-06b, WF-08, WF-09 and V-2. Those pending designs do not block ordinary workflow messages through decision 8.

| ID | Finding and concrete case | Evidence | Severity | Fix |
| --- | --- | --- | --- | --- |
| NEW-5 | Under default replica identity the current decoded delete image has null non-key columns rather than a full prior row. An update may omit the old tuple; when PostgreSQL supplies one it can be a key tuple, including for an unchanged externally stored identity value. The reader must not present that as a full old image. | `services/cdc-reader/src/replication.rs::Relation::unavailable`; PostgreSQL 18 tuple construction [D16] (F) | Medium | Decision 17. |
| NEW-2 | A model with a `project_id` column: a delete gives null there, and the message enters the redelivery loop (workflow doc). No model has the column today. | `crates/event/src/matching.rs::row_project` (F) | Medium | Decision 17. |
| WF-01 part 2 | In the current remove-and-list format, an `unavailable` entry can cost more than the value removed, so a trim can grow the event and contribute to refusal. | `crates/event/src/reader.rs::trim_message` (F) [D15] | Low | Couple the strict-shrink rule to decision 17's replacement format; do not commission a separate long-lived repair of the list that decision deletes. |
| NEW-4 | Trimming removes every old value before any new value. An event with one large new column loses every old value first. | `reader.rs::trim_message` (F) [D15] | Low | Sort candidates from both images together, largest first, in decision 17's trimming change (ruled 2026-11-21). |

- **No evidence:** WF-01 part 1 (real only after the placeholder ships), NEW-6. Decision 18 removes both anyway.

**December 12 follow-up.** Section 27 owns CDC-01 through CDC-04 and the related deployment findings DEP-01/DEP-02 at its newer baseline. These address reader/recovery and deployment structure; they do not settle the incomplete workflow design or change decisions 17, 18, 24.6 or 25's event-format, actor, capture-policy and routing contracts.

**Targeted source re-check at `26ed2df9`.** The `unavailable` list, old-then-new trimming order, identity-or-primary-key `key_columns` lookup, `row_project` check, `history_actor`, and run/root/depth causation still exist. Decisions 17/18 have not implicitly landed through the recent reader changes. This re-check covers those named CDC symbols only. [D15]

## Decisions

Each decision gives the problem, the ruling or proposed direction, and the state on its stated baseline. Section 27 distinguishes the explicit no-ordering ruling from the remaining deployment recommendations and design work. Decisions 2, 3 and 20 are in the edge and workflow docs.

### 1. Host shutdown and two hosts (slice 1 PC-01, PC-02, NEW-1)

**Problem**

- With one host pod there is one copy of each application and no alternate during its absence. Graceful shutdown drains within its bound; abrupt loss or deadline expiry can interrupt requests.
- With two hosts, a stopped host's address stays listed for about 30 s (constant F, sequence I). The web proxy retries a refused connect twice (F, `services/web/src/upstream.rs::CONNECT_RETRIES`).
- A host rollout can leave no host running the application for a time (I). The stock host template has no `minReadySeconds`, no rollout strategy and no spread fields (F).

**Ruled**

- Stock shutdown order. No wait for operator stops.
- Two hosts and `WorkloadDaemonSet`, pending a cluster test.
- The test is a plan step and comes first. It needs the owner's go-ahead before it starts. It measures: how long a stopped host's address stays listed, whether a rollout leaves no host running the application and for how long, and which nodes the two host pods land on. Record the effective Deployment strategy and Pod/Workload readiness timing with that baseline; evaluate additional rollout/readiness/placement settings only if the observations require them.
- Ruled on the test results: a PodDisruptionBudget or not, the rollout gap, and whether host pods must spread across nodes. A spread rule would revise the 2026-11-20 ruling that deleted the host spread values.
- Release wait: the chart puts the package digest in the workload template, because `WorkloadDaemonSet` copies template annotations to each host's copy (F, upstream `workload_daemonset_controller.go::createWorkload`). The wait checks both annotations on each copy, and that the desired, updated and ready host counts are equal and above zero. The deploy worker's role gets read access to `workloads`.
- A release may finish while a host is missing. It reports only the hosts that took it. A missing host is a host fault, shown by pod and host status.

**On main**

- The host serves through the drain delay, so the test measures that order.
- The wait for operator stops is still there.
- `host_pods` is an environment setting, default 1, minimum 1. It sets the host pod count and enters the database connection limits (F, `crates/env/env.schema.json`, `crates/env/src/platform_env.rs`, `crates/env/src/env/ensure.rs`).
- The application is a `WorkloadDaemonSet` with `replicasPerHost: 1`. The package digest and the release revision are annotations in its template (F, `deploy/charts/app/templates/workloads.yaml`).
- The release wait now reads the `WorkloadDaemonSet` and each current, owned, non-deleting Workload copy. It checks template/copy digest and revision, Ready, positive desired counts, equal desired/updated/ready counts and the expected copy count. It does not require an operator generation stamp that is not supplied. The deploy worker can list Workloads (F, `crates/kubernetes/src/deployment_components.rs`, `deploy/charts/project/templates/operations.yaml`). [C1]
- `two_host_pods_admit_and_lease_each_run_once` is an ignored PostgreSQL/service test using two pools: admission is sequential and leasing concurrent. It is not two Kubernetes pods and tests no placement, routing or rollout. It was not executed here (F, `services/host/src/host/workflow/admission.rs`). The workload template schedules a workflow service with each application copy. [C2]
- The cluster test has not run. The three points ruled on its results are open: host pods have no PodDisruptionBudget, no `minReadySeconds` and no spread rule (F, by search of the env charts).
- Migration code came with it, against the greenfield rule: role rules and a quota line for the old `WorkloadDeployment`, marked in the charts for later removal (F, `deploy/charts/project/templates/operations.yaml`, `deploy/charts/env-boundary/templates/rbac.yaml`, `deploy/charts/env-boundary/templates/quota.yaml`).
- Node roles, when turned on, put host pods on host nodes. They do not spread them, and they are off by default (F, `crates/env/src/node_role.rs::place`). Two host pods can land on one node (I).

**Facts for the open points**

- A PodDisruptionBudget acts on evictions such as a node drain, never on a Deployment rollout (F, Kubernetes docs "Disruptions").
- Default Deployment `maxUnavailable` is 25%, rounded down; at two replicas that already allows zero unavailable Pods. `minReadySeconds` delays availability after Pod readiness, but does not itself prove each application copy is ready. Neither an explicit `maxUnavailable: 0` nor spread/minReady settings substitute for the baseline availability check. [R13]
- A host that comes back gets workloads from the current template (F, upstream `syncHost`). How long that takes is NV.

**Status, 2026-12-15**

- The cluster test ran on kind. The [corrected runs](../operations/host-handover-2026-12-14.md#corrected-runs) replace the "0 failed reads" conclusion of the first runs, which is withdrawn (`wamn-ea7dx`).
- In the corrected runs, each request read a seeded widget through the edge. All 3,774 requests with one host pod and all 4,895 requests with two returned the widget, with no timeout. No time had no host that ran the application, and no time had no ready address.
- Bounds: short reads at 10 requests each second, one run for each case. The rollout replaced the host image with the same binary in a new image.
- The test does not cover writes, long requests, the loss of a node or a higher load.
- The run with one host pod ended red after the measurement, in the trace capture (`wamn-dfuk7`). Its measurement files are complete.
- Still open: the spread rule, the PodDisruptionBudget and a run on GKE.

### 4. Tabs revoke each other's login (slice 6 WP-02)

**Ruled.** A reuse window in identity, fixed at 30 s. Not a setting. No Web Lock in the browser.

- A second use inside the window gets a new session in the same login. It can create another renewal credential row; the ruling requires no new table or column, not zero additional stored rows.
- Concurrent successful renewals can leave unused credentials in the same family. They expire with that login and are deleted when expired-family pruning cascades; they are not permanent orphan records. This is an accepted cost of the grace rule. Returning an identical successor is not an existing-schema lookup: only a digest of the random secret is stored, with no recoverable successor. Do not add credential recovery/storage machinery just to eliminate those rows (F, `identity/password_login.rs::credential`, `deploy/sql/system/0001_initial.sql`).
- A replay keeps the user, membership and revoked-login checks. It does not restart the window, so it must not rewrite `consumed_at`.
- The change is a condition on the existing `consumed_at` column. No new column or table (F, `identity.renewal_credential`).
- Costs taken: a stolen renewal token works for up to 30 s after the true user renews, and that session can then be renewed. Two tabs can hold two sessions of one login. An org cannot shorten the window.
- Prior art: Okta defaults to 30 s, Supabase to 10 s, Cognito allows up to 60 s, Auth0 offers it. RFC 9700 section 4.14.2 revokes on reuse and gives no grace period. The window departs from it.
- Focused checks: reuse inside the window succeeds without changing the original `consumed_at`; reuse after that fixed window revokes the family; an already revoked login never succeeds. The current unconditional `consumed_at` update must not slide the window.

### 5. Pages loaded before a web release (slice 6 WP-05)

**Ruled.** Reload once when a script chunk fails to load.

- The platform UI and wamn's application shell listen for `vite:preloadError` and reload, with a guard against a reload loop. Vite documents this handler.
- The proxy keeps serving the current release only.
- Accepted: the user loses unsaved input on that reload. A page whose entry script is gone stays blank until a manual reload.
- Client-built applications handle this themselves. Today's example app clients have no dynamic import, so the handler has nothing to catch there (I).

### 6. SQL analysis (slice 2 AC-08, NEW-1, NEW-2, NEW-3, V-1)

**Problem.** One wrong result at run time: V-1, missed change events. The rest is build time: valid SQL refused, or a developer check skipped. Inserts are not affected (I).

**Ruled**

- SQL analysis is help for the developer. It is not protection: the host runs any SQL text a component sends (F, `crates/plugin/src/query.rs::transaction_query`).
- One walk over the whole parse tree finds a statement's tables and inserts. Three readers use it: `sql_analysis.rs::analyze`, `materialize.rs` and `changes.rs::changes_select`. It reuses the walk in `build.rs::validate_returning`. For each table a statement touches it records the table name, whether the statement inserts into it, and its constraints. No columns.
- Ruled 2026-12-10: `catalog.rs::target_calls` and the CHECK reader in `generate.rs` stay as they are. `target_calls` reads which functions a view's projection calls and must not enter subqueries. The CHECK reader matches one expression and walks no tree. Neither has a wrong case. This replaces "no second walk anywhere".
- Five checks are removed: a read operation that writes or locks, a write through a view, a write to a history table, a hard delete on a model with a tombstone delete, and custom SQL that sets a number or actor field. The first four are build refusals today, not warnings (F, `crates/package/src/manifest.rs`, `crates/codegen/src/generate/validation.rs`). The fifth was not re-read.
- A reference to a reserved control table becomes a warning. Today it is a refusal too.
- A fact the generator needs and cannot derive stays a build error.
- Package document: `select_fields`, `update_fields`, `lock` and `delete` leave. `insert_fields` becomes yes or no per table. `constraints` and the relation names stay.
- What is lost: a read that writes fails at its first call, not at build, because reads run in a read-only transaction. A write to a history table gets no refusal.
- Owner's view, not a ruling: the analysis as a whole looks like accidental complexity.

**What the build still needs from the analysis (F)**

- The relation that defines a mapped constraint, for the generated error entry (`crates/codegen/src/generate.rs::custom_operation_constraint_origin`).
- The view, key and link facts, for the generated changes SQL (`crates/codegen/src/changes.rs`).
- The relation names, for the package's schema at publish and for whether a read route has an ETag (`crates/release/src/publish_release.rs`, `apps/guests/ingress/src/entry.rs::list_etag`).
- Whether a statement inserts, for the check that refuses an insert by a command idempotent by state (`crates/package/src/manifest.rs::refuse_inserted_row`).

**From the re-check**

- Also needed: remove the "declares no SQL access" refusal when the column facts go. If it stays, every read relation is refused (I).
- Settled: every tracked package with SQL has a model.

### 7. A warm build trusts damaged output (slice 2 DT-05)

**Ruled.** A skipped build checks every digest stored in the marker and the migration file list. Any mismatch runs the full build. Today a `wamn.json` mismatch is an error; it becomes a rebuild.

- No measurement step.
- F: the marker already stores every output digest, and publish already makes the same check (`crates/release/src/release_package.rs::verify_package`).

### 8. Unified diagnostic logging (slice 2 DT-08; connections and workflows)

**Decision, amended 2026-12-15.** This audit owns the logging design. Application messages, workflow messages, connection diagnostics and native platform diagnostics use one event contract, one collection mechanism and one archive format. Decision 24.4 supplies connection capture policy. The separate logging spec is superseded.

The implementation is deliberately small: **structured JSON on stderr → stock Fluent Bit → immutable gzip JSON lines in the existing object store → a bounded DuckDB child process invoked by control**. It adds one packaged query binary, no logging database or separately deployed query service. Kubernetes keeps the emitted text for immediate debugging. Tracing keeps its existing export path.

Collector sizing, batching, retention routing and reader resource budgets are deployment configuration under decision 26. Preserve this section's initial defaults and validate compatible effective limits when they change. A query's limits stay fixed for that invocation; changing the operator's configured budgets must not require rebuilding the encoder or query image. The event schema, trusted authority and redaction contracts remain code contracts.

#### 8.1 What is unified, and what remains state

| Information | Owner and purpose | Decision |
| --- | --- | --- |
| Application, workflow and integration messages; connection request/response diagnostics | Shared diagnostic logger and archive | One schema, collection path, retention policy and authorized reader. |
| Proposed `platform.connection_log` and `platform.connection_log_level` | Per-call SQL logging proposed in the earlier audit | Withdrawn. No table, independent SQL append, SQL pruning job or separate connection-log API. |
| `platform.connection_event` | Existing connection lifecycle and OAuth operational history | Keep. OAuth reads the latest refresh outcome to decide token health and its 30-second retry cooldown. It cannot depend on archive delivery. |
| Integration checkpoints and other application state | Proposed `platform.connection_state`, through `wamn:connection/state` | Durable SQL data; see 24.3. |
| `platform.write_log`, to become `platform.write_claim` | Write idempotency | Keep its transactional behavior; finish the rename in 24.5. |
| Workflow progress, leases, retries and deduplication | Workflow engine's durable state | Workflow design is incomplete. Keep correctness in its durable owner; this audit does not prescribe new workflow tables or a new event protocol. |
| Authentication/security records and existing business history | Their existing transactional owners | Do not replace or delete them as part of logging consolidation. A diagnostic may refer to a durable record. |

Diagnostics are best effort and asynchronous. An emitted event may survive a guest rollback; it is not atomically committed with a business effect. Crashes, disk exhaustion and node loss can lose events; collection retries can duplicate them. Logging failure never retries a business call, reverses its success, or changes an idempotency decision. Runtime code does not query the archive to recover state. There is no diagnostic outbox, workflow replay from logs or synchronous upload acknowledgment.

#### 8.2 The common interface and trusted context

**Owner decision, 2026-12-15.** Application code calls `wamn_guest::log(level, message, fields)` for structured logs.
The host still serves stock `wasi:logging` for plain text. It never parses guest text for structure.
See [diagnostic logging](../architecture/execution.md#diagnostic-logging) for the event format, trusted identity and limits.

Native Rust services use `tracing` and the shared JSON encoder and import no WIT.
Keep the encoder independent of the Wasm runtime so the CDC reader can log without linking `wash-runtime`.

Replace workflow diagnostic calls to `eprintln!` with the same function. Add run and node identifiers only when the host knows them.
Send safe connection outcomes to the application audience only with complete trusted application identity.
Keep internal errors and unattributed output in the platform audience, even when application coordinates are available.

Use the event fields and limits in [outbound HTTP diagnostics](../architecture/execution.md#outbound-http-diagnostics) for collection and reading.
Read absent optional values as null. Preserve cluster, namespace and source metadata during collection.
JSON escaping can expand the two bodies to about 12 MiB. Test both limits together with escape-heavy inputs in the real collector image.
Configure CRI reassembly above the line limit and size Tail buffers separately as in 8.3. [L18]

#### 8.3 Collection, deployment and local debugging

Use a thin `deploy/charts/logs` wrapper around the stock Fluent Bit chart. Run one collector DaemonSet on nodes hosting the selected WAMN containers: host, control, identity, web proxy, CDC reader and platform jobs. Match their actual container/namespace identity; do not limit collection to host nodes while claiming all platform services are covered. When node roles are enabled, include the required scheduling tolerations. Exclude the collector's own archive input to avoid recursive failures.

Mount container log sources read-only. Keep Tail's offset database and output buffers in separate bounded, persistent node-local directories. This handles collector restart on the same node, not node destruction. Use a dedicated logging namespace for its required hostPath policy; do not weaken workload namespaces. Reuse the stock Kubernetes metadata filter with minimal read-only Pod/Namespace access, no Secret access, `Use_Kubelet Off`, and annotation-directed parsing/exclusion disabled. Configure CRI partial-record reassembly before parsing JSON. Retain noncanonical lines from sources in platform namespaces as platform text with observed timestamps. A record from an org or environment namespace that is not a valid event is never archived with its content. The collector archives a small platform record in its place, with a fixed message, time, cluster, namespace, pod, container, byte count and severity info. [L6]

Status (main): Tail's offset database and its WAL have no byte bound. A hard bound needs a node filesystem quota or a separately sized filesystem; see `deploy/charts/logs/README.md`.

Set SERVICE `multiline_buffer_limit` to **`20971520` bytes (20 MiB)**. The pinned version's default is 2 MiB and applies to CRI reassembly; overflow truncates/emits partial content rather than splitting the original event losslessly. Require zero multiline truncations for a valid maximum-size fixture. Raw integer bytes avoid differing unit conventions across multiline and Tail settings; suffixes are supported. Tail buffers cover physical CRI lines: do not allocate the full multiline cap as every Tail file's initial buffer. [L6] [L18]

Use native GCS output on GKE with a dedicated workload-identity service account, and S3 output against the existing RustFS instance on kind. The image is **AWS for Fluent Bit 3.5.13**, which reports Fluent Bit 5.1.5, pinned by digest in the [collector check](../operations/collector-check-2026-12-17.md); the stock chart candidate is 0.59.0 with an explicit image override. Record the exact chart lock when the chart is built. Both outputs write `format json_lines` with `compression gzip` and no added date key. No custom collector image is planned. [L7] [L8] [L9]

Start with a short upload timeout and modest batching, for example 30 seconds and a **5 MiB buffered-data upload target**, one output worker. The target is not an individual-record ceiling: the pinned GCS/S3 outputs buffer complete batches/chunks, which can exceed it. These are starting settings, not measured capacity, freshness guarantees, or whole-process memory bounds. Configure explicit disk/memory limits and documented overflow behavior. In particular, set a finite plugin-owned **`store_dir_limit_size`** for the chosen GCS or S3 output, accounting for all output instances; an engine `storage.total_limit_size` does not bound this separate store. Set `use_put_object On` for the S3 output. Ordinary output success counters can mean local buffering, so qualification must observe completed archive objects and failure behavior. Use the coarser organization/hour grouping in 8.4 to reduce sparse per-app files. No converter, compactor, catalog service or per-hour completion manifest is needed. [L7] [L8]

On GKE, grant collector write access and each org control reader only its permitted application prefixes. On kind, provision separate writer/reader credentials and verify equivalent GET/LIST restrictions with the pinned RustFS version; do not distribute root bootstrap credentials to org controls. Reuse WAMN's existing storage provisioning and `wamn-storage` clients. Wire settings, mounts and network policy through the existing platform/org installers. Create the dedicated namespace and required credential Secrets before the Helm install that waits for collector readiness. [L10]

For every service moved to this collector, ensure `OTEL_LOGS_EXPORTER=none` after its collection is qualified; retain that setting where it is already disabled. Complete guest wrapping before switching host collection. Leave unmigrated services, tracing, sampling and trace retention alone. Existing OTLP log objects may expire under their old policy; no historical-format reader is required. [L11]

Status: where the platform collects logs, the host sets `OTEL_LOGS_EXPORTER=none` (main). The setting comes from the org inputs, not from the cloud provider. The kind collector journey shows that host events still reach the archive. Where the platform does not collect logs, the host keeps its OTLP log export. The CDC reader has no OTLP log export, so it needs no change.

**Raw logs remain available.** Fluent Bit reads container files; it does not replace or delete them after upload. An operator can use `kubectl logs`, `kubectl logs --previous` where a previous container is retained, or authorized node access to the CRI files. These contain emitted text/JSON, including structured connection records subject to redaction. Node rotation and container/node lifetime limit this history; it is not the archive's retention period. The archive preserves event field values, not original JSON spacing, escaping or CRI framing. The archive reader can return JSON for convenient debugging. Panic text and other raw text from org and environment namespaces is only in the container log files, because the archive keeps only the replacement record for it. [L12]

Kubelet's documented defaults are 10 MiB per log file and five files. This is a periodically checked rotation threshold, not an atomic record-size cap. A large event can consume local history quickly, and rotation can overlap a fragmented write. Kind is pinned to v1.37.0; the documented GKE deployment is Standard with explicit node pools. Record actual kind/GKE settings and exercise rotation during the existing full-size-event qualification. Decision (2026-12-18): the collector does not promise a whole event when a rotation happens inside it. An event split this way is lost to the archive, and diagnostics are best effort (8.1). The body caps stay, and no chunking is added. The [collector check](../operations/collector-check-2026-12-17.md) part "Rotation" shows the split with the pinned image. `kubectl logs` reads the current file; older rotated files may remain on the node. Do not promise a minimum local debugging window or infer an exact eviction rate from five times the nominal threshold. [L12] [R1] [R9]

#### 8.4 One archive and one retention policy

Keep the previously agreed severity retention and apply it to **all diagnostic producers**:

| Event severity | Retention class |
| --- | --- |
| `critical` (the earlier connection `fatal`) and `error` | 90 days |
| `warn` | 30 days |
| `info` | 14 days |
| `debug`, `trace` | 7 days |

Author this mapping once in deployment configuration and generate collector routing and object lifecycle rules from it. It is not a new SQL lookup table or per-application setting. A connection configured at `debug` still emits successful calls at `info`; thresholds do not change event severity or retention.

Use the same layout on both stores, with four retention prefixes and application/platform audiences separated below them:

```text
logs/retention=<days>d/apps/org=<org>/hour=<UTC-hour>/<uuid>.jsonl.gz
logs/retention=<days>d/platform/cluster=<cluster>/hour=<UTC-hour>/<uuid>.jsonl.gz
```

Four prefix lifecycle rules cover the entire archive; each org reader receives access to its own four application/org prefixes. All four share one query budget. Application output tags contain retention class, audience, org and event hour; platform tags contain retention class, audience, cluster and event hour. Keep `env`, `project` and `app` as trusted row columns, rather than separate upload streams. `unify_tag` is a setting of the GCS output: keep it off on GKE so different organizations, audiences and retention classes do not mix. The S3 output has no such setting. Idle scopes do not imply periodic empty uploads. Generate explicit unique filenames with `$UUID` and encode path/tag components unambiguously. Normalize actual stored keys: GCS configuration starts `logs/...`, while S3's request key format starts `/logs/...`.

This grouping does not broaden control's existing planned org-prefix grant. It reduces sparse files at the cost of reading other applications' records within an org/hour. Authorize the requested full application scope before listing, then apply exact audience/env/project/app row predicates before deduplication, ordering and limiting. Those extra scanned records count against the same file/byte/deadline budget. No adaptive partitioning or compaction service is introduced.

Compute event hour in the record/tag. Inspected GCS plugin source expands time templates using upload wall clock, so time placeholders alone are unsuitable for delayed events. Completed objects are immutable. Readers list the requested hour prefixes afresh, so a late upload is discoverable; an hour is never permanently closed. [L7] [L8]

The reader applies the severity policy to event age. Physical lifecycle age is object age after successful upload, with asynchronous deletion, not exact event-time erasure. Keep old OTLP/traces lifecycle rules scoped to their old prefixes; an old whole-bucket 30-day rule would prematurely delete the new 90-day objects. The same four-class policy applies to both application and platform diagnostics. Validate lifecycle support on the pinned RustFS deployment before claiming parity. [L13]

The archive is gzip-compressed JSON lines, written by the stock collector on both stores. Object names end in `.jsonl.gz`. Partitioning, retention and permissions do not change. Parquet was dropped because the stock S3 output infers each column's type from the values of one upload and has no schema setting: date-like text such as `2026-12-17` became a timestamp, and the original text was lost ([collector check](../operations/collector-check-2026-12-17.md), reproduced at `3db0ec39e`). Parquet is looked at again only when a stock collector takes a schema on both stores and measured read cost calls for it. The reader states every column's type and uses no inference: text fields are text, and the event time is parsed in the query while the original time text stays in the result. `fields_json` is already a JSON string in the event. No converter, mixed format or automatic fallback is added. [L14] [L15]

The later GCS check must cover one difference: the GCS output sets `contentEncoding=gzip` on the object. That check shows that the downloaded bytes are the stored gzip bytes and not a decoded copy, that object sizes are counted as stored, that DuckDB reads the objects the same way as on RustFS, and that the download budget holds.

#### 8.5 One authorized reader

Add one native **`log.read`** route in existing org control, on the management origin of decision 21. It accepts typed org-derived env/project/app scope, a bounded time range, severity and optional connection/run/trace filters, and a result limit. It returns the existing native JSON response shape. Application, workflow and connection views use this same route with different filters. No arbitrary SQL, object path or URL is accepted.

Use one **`log.read` permission** for application diagnostics, including captured connection payloads. Org admins and project admins of the named environment also qualify. This read-specific authorization must be implemented explicitly. Current control authorization rejects ordinary `Granted` routes, so adding a route enum alone is insufficient. Reuse current membership and application-grant authority in a narrow read branch; do not open general control operations to application grants. An admin-only first endpoint is not the complete developer logging capability required here. [L16]

Authenticate and authorize the full scope before listing objects. Permit retained history for a known inactive application/environment when current caller authority permits it; retain current restrictions for inactive projects/orgs. An application permission does not permit platform-prefix queries or pod/node log access. Platform logs remain operator-only, even if they contain matching app fields.

Control streams objects only from its known organization/hour prefixes through `wamn-storage`, into an owned bounded directory on its existing disk-backed `/work`. Run a **pinned DuckDB CLI child per admitted query**, with an in-memory database and this private directory as its working directory. Control writes one small `params.json`; a fixed packaged SQL script reads it with explicitly declared column types, including nullable filters, timestamps and the validated row limit. Request values are data, never SQL text or command arguments. The script reads a fixed `data/*.jsonl.gz` pattern containing only the already selected objects, staged under control-generated filenames. Empty selections return before launching the child. No SQL literal escaping or shell is needed. [L10] [L16] [R2]

Use fixed direct arguments such as `duckdb -no-init -batch -bail -no-stdin -jsonlines -f /etc/wamn/log_read.sql`. Disable `autoload_known_extensions`, `autoinstall_known_extensions` and `allow_community_extensions`. The normal DuckDB 2.0.1 build links JSON; verify it in the packaged binary with downloads disabled. With the child's working directory already set to its private request directory, use `SET allowed_directories = ['.']` before `SET enable_external_access = false`; v2.0.1 canonicalizes relative entries against the process working directory. Exercise that arrangement in the existing packaged-binary qualification. Without the allowance, disabling external access would also block local JSON reads. Keep bounded spill files there. After access controls and memory/thread/spill settings are complete, `SET lock_configuration = true` may be used as additional protection against later setting changes. Package the checked binary/script in the existing control image and record its exact version/digest. No persistent DuckDB state, worker pool, remote DuckDB credentials or separate query pod is required. [R2] [R11]

Admit one query per control replica initially; additional log reads receive a retryable busy result without joining a queue. Other control routes do not take that permit. Replicas own independent request scratch and query state, so this limit does not require a global coordinator or sticky routing. Today's single control replica therefore supplies one concurrent log query per org. Extra replicas depend on decision 23's readiness review; extra per-replica concurrency requires a revised resource budget, and neither is an initial correctness prerequisite. Set fixed total time/file/download-byte/row/**encoded-response-byte** limits, and DuckDB memory/thread/spill limits. The total listing/download/query deadline stays below the existing 60-second client timeout, leaving time to terminate the child and return a failure. Cancellation/deadline kills and reaps the child before releasing the permit and scratch. Read stdout/stderr through bounded private pipes; result rows must not become process logs. A row limit alone does not bound body-bearing results. No `Writer` guard or SQL transaction spans archive work.

DuckDB's `memory_limit` is not a hard total-process bound. The child reduces crash/lifetime coupling but still shares control's container cgroup. `RLIMIT_AS` bounds virtual address space, not RSS; it can reject an otherwise healthy query because of allocator reservations and mappings. Qualify the selected binary, allocator configuration and address-space backstop together, leaving explicit room for control, downloads and result buffers under its current 2 GiB limit. Supported Linux builds use jemalloc and accept `DUCKDB_JE_MALLOC_CONF`; a small arena count and shorter dirty-page decay are optional measured tuning, not mandatory architecture or a memory-isolation guarantee. If the bounded query does not fit, refuse it and revise its budget rather than raise control's exposure silently. Independent memory isolation would require a separately limited container/cgroup; it is not promised here or added by default. [L17] [R2] [R3] [R10]

Recheck exact audience and authorized scope in the query. Normalize supported optional columns; deduplicate non-null stable event IDs before ordering and limiting. Do not deduplicate by message text or invent IDs for unknown raw output. Empty prefixes return an empty result. Resource limits or failed/schema-invalid objects produce an explicit incomplete/refused result, not silently skipped data presented as complete. Visibility means uploaded records presently available, never proof that every call was recorded.

Status (branch `log-grants`): `log.read` is a granted control route, served on the management origin `mgmt.<org>.<domain>` of decision 21 only. An org admin or a project admin of the named environment can read logs. Any other caller reads logs only with current access to the named project and environment and an active role with the `log.read` permission in that project environment. The system database decides admin and current access: control checks `identity.has_project_access` before it reads a project role, and the project database's `admin` role does not admit a caller to `log.read`. The permission is the route operation `wamn-control:log/read`, as for other granted routes. A grant covers every app of that project environment, captured connection payloads included. Control reads the caller's roles in the project environment database through the administration login, with the grant read of the host (`wamn-6fjy0`). The owner decided that the reader has no `RLIMIT_AS` backstop. The DuckDB memory limit and control's container limit bound it. The response limit of the reader is 15 MiB, so the whole response fits the CLI's 16 MiB limit.

#### 8.6 Implementation order and acceptance

| Work | Existing ownership / concrete result |
| --- | --- |
| 1. [Shared emission](../architecture/execution.md#diagnostic-logging) | Built and merged from branch `log-emission`: the encoder, `wamn:log`, the host adapter on cluster and edge, the guest helper, the limits and the P2 and P3 printed-output wrappers. Known limit: Wasmtime copies guest arguments into host memory before the size check. The check bounds parsing and storage, but not that first copy. |
| 2. Connection diagnostics | The host implements [outbound HTTP diagnostics](../architecture/execution.md#outbound-http-diagnostics), [guest blobstore diagnostics](../architecture/execution.md#guest-blobstore-diagnostics) and [signed inbound route diagnostics](../architecture/execution.md#signed-inbound-route-diagnostics). The deployed host pod check remains open under `wamn-6n1sb`. Diagnostics for native file routes remain unbuilt. See 24.4. |
| Collection and storage | Built for kind and merged to main: the [logs chart](../../deploy/charts/logs/README.md), the kind store with its writer key and lifecycle rules, and the logs release in `wamn platform deploy`. The kind check passed (`wamn-537z7.5`). GCS output, GCP IAM and the GKE check stay unbuilt. |
| Read path | Built: the pinned DuckDB CLI and `/etc/wamn/log_read.sql` in the control image, the bounded query child (`wamn-7fo2u.1`), and the archive selection with budgets, one permit and one deadline (`wamn-7fo2u.2`) ([log reader check](../operations/log-reader-check-2026-12-18.md)). On main: the `log.read` control route for org admins and project admins, `wamn logs read`, the store settings and optional reader key mount in the org chart, the reader account in kind tooling, and the kind journey (`wamn-7fo2u.3`, `wamn-7fo2u.4`). There is no `RLIMIT_AS`: the DuckDB memory limit and the container limit are the bounds. On branch `log-grants`: `log.read` through application grants, with the `log.read` permission covering every app of the project environment (`wamn-6fjy0`). Open: the GCS output and check. |
| Workflow messages | Existing guest helper at workflow diagnostic call sites; established run/node correlation only. No dependency on finishing the workflow persistence redesign. |

Check connection settings on the next call and enforce the body limits and redaction rules.
Read gzip JSON-lines objects from Fluent Bit with the stated columns, and verify the field values and body limits.
Verify that DuckDB queries cannot cross org, application or audience boundaries.
Check that cancellation and resource limits release temporary storage.
Then run one approved product journey from emission through upload to read.

### 9. Package tags on the registry (slice 2 DT-06)

**Ruled.** The platform repository `wamn` uses immutable tags. This waits for a separate repository for the build cache.

**Owner decision, 2027-01-02.** The repository of an org allows moving a tag, because a build server publishes each commit. Deploys use digests.
The build cache tag `buildcache` moves with each build (`xtask/src/platform.rs`). With immutable tags on `wamn`, the cache push fails. So the cache needs its own repository first (`wamn-8aaue`).

- On main `docs/operations/gcp.md` says the `wamn` repository permits tag updates (F; the live setting is NV). So the ruling turns immutable tags on. That GCP change needs the owner's authorization.
- On wamn-dev a changed package gets a new version. No operator step clears a tag: with immutable tags Artifact Registry does not allow removing a tag or deleting a tagged image (F, Google docs "Update repository settings").
- The publish code does not change. On a registry that permits tag updates, a republish under a tag stays allowed.
- No lock for two publishes of one tag. On GCP the registry refuses the second.
- `gcp.md` drops the `releases` repository.

### 10. Blobstore key names (slice 3 DS-09, slice 5 NEW-2)

**Ruled.** Keys are stored as written.

- `crates/storage/src/store.rs::ObjectPath::new` uses `Path::parse`. No encoding and no decoding. `list()` returns keys that `get`, `head` and `delete` accept.
- A key that ends in `/` is refused (`crates/blobstore/src/confinement.rs::resolve_key`). `Path::parse` refuses a `.` part and an empty part such as `a//b`.
- The 1024-byte check becomes exact.

### 11. Body read before authentication (slice 3 DS-04)

**Ruled.** Authentication runs before the body is read, except on a signature route, where the signature covers the body.

- Native application host routes authenticate first, as native control routes do (`crates/http/src/native_routes.rs::respond`).
- The ingress guest authenticates first on every other route (`apps/guests/ingress/src/lib.rs::try_handle`).
- The `WasiBody::next_chunk` comment is wrong today and is corrected. The `respond` comment is updated with the change.

### 12. Status for a wrong-shaped payload (slice 3 DS-05)

**Ruled.** Every native route answers a shape failure with HTTP 400, code `schema-invalid`, and the JSON pointer of the bad value in `data.pointer`. `docs/architecture/execution.md` already states this, and the ingress guest follows it.

- `crates/app/src/native_routes.rs::parse_route` and `services/control/src/control_route.rs::decode_route` become one function.
- Control routes that answer 200 with a declared `invalid_input` for a shape failure answer 400. They keep `invalid_input` for a value the route itself refuses.
- File JSON routes use `schema-invalid` in place of `invalid-input`. The file upload route uses a third spelling, `invalid_input` (F, `crates/plugin/src/blobstore/file_route.rs`). The ruling does not name it.
- In scope on main: the user lookup route (503 today) and the file lookup route (`services/host/src/host/app_route.rs`).

### 13. What one project's authors can do to each other (slice 3 NEW-1, V-1)

**Ruled**

- Write log: claim, read, finish and release go behind platform functions. The app role loses every right on the table (2026-12-10). Done in the same change as the rename in 24.5.
- Component rule: the deploy worker runs `wamn_component_policy::validate_app_member` again when it opens a package by digest.

**From the re-check**

- Built on main without the rename: five functions, and the app role has no right on the table (F, `deploy/sql/project/0002_write_log_functions.sql`, `deploy/sql/project-grants.sql`). This narrows NEW-1. It does not end it: the app role may call the functions for any operation and key (F). That is inside trusted app SQL.
- A project still cannot reach another project. Each has its own database.

### 14. A forged OAuth callback (slice 4 CP-02)

**Ruled on 2026-12-30.** The OAuth sign-in finishes in the console. The user who started the authorization is signed in there, and control finds the pending row by `state` and by the caller. This replaces the signed `state` of `9cbee453e` and the planned browser cookie.

**Built** and merged in `b7eec6a6d` (epic `wamn-1yvn7`).

- The redirect address stays `https://mgmt.<org>.<domain>/oauth/callback`. On the management host, web serves the console there. On an application host it answers 404.
- The control route `connection.finish_authorization` takes `state` and either `code` or `error`. It applies the normal admission for the environment that `state` names.
- Another caller gets the same answer as for an unknown `state`.
- PKCE, the ten-minute limit, single use, the generation check, the lease, the admin check just before the save, and the connection events stay.
- The console keeps the returned values in memory and removes them from the address bar. It finishes only after a click, with a warning.
- The CLI still prints the provider address. The user finishes in the console, signed in as the same user.
- Two authorizations at once each have their own pending row, so both can finish.
- Only a principal of type `user` can be a project admin, and such a user signs in with a password. So every caller who can start an authorization can also sign in to the console.
- The Secret `wamn-oauth-state`, its mount and its checks are gone. `wamn-oauth` stays, because it encrypts the PKCE verifier, the credentials and the tokens.

**Why.** The session of the console binds the authorization to its user, so no second binding is necessary. A forged request needs the session of a project admin before it costs project database or Kubernetes work, so CP-02 is closed without a signature. The main session cookie stays `SameSite=Strict`: the page loads without it, and the console sends its requests from its own origin. [R4] [R5]

**Accepted risk.** An admin can still select Finish after someone else gave consent. The [accepted risks](review-restructure.md#accepted-risks) describe the case.

### 15. How identity stops (slice 4 CI-08, V-1; slice 6 NEW-1)

**Ruled**

- Identity handles SIGTERM, stops accepting, ends idle keep-alive connections and drains open requests with a time limit.
- An `accept` error is logged and identity continues after a short wait, as control does.
- A task panic still stops the process. A healthy second pod can provide capacity, but placement, correlated failure and actual failover coverage were not verified; two replicas alone do not guarantee a gap-free service.
- Delivery tasks are not waited for. A recovery mail can go out with no delivery row. Accepted as Low.

**From the re-check.** Control's drain cannot be copied as it is. Control turns keep-alive off; identity keeps connections alive, so a copied drain would wait on idle connections until the time limit (F, `services/control/src/lib.rs`, `services/identity-service/src/lib.rs`).

### 16. Status copies and the writer in `set_status` (slice 4 CP-01)

A status change is an admin turning a project or an environment on or off.

**Ruled.** Status copies follow the design of user grants.

- The system flag is committed first, for off and on alike. The same transaction takes the next version for the org.
- Read effective project-and-environment status and its version in one coherent committed snapshot. A copy applies a write only when its version is higher. Reading the flags and version separately can stamp stale status with a newer version.
- The writer is released before the slow work. No lock is held across a call to another system.
- The route writes the copies and returns the incomplete refusal when one fails.
- Control's 60 s pass also sends the current status to each active project environment (`services/control/src/retention.rs::identities`). It repairs a missed write, a pod death and a database with no row.
- Preserve the existing NATS revocation effects as well as project-DB status. Use existing identity maintenance/retry behavior for missed NATS publication; add no logging-based repair queue.
- It holds for any pod count.
- Default taken, not ruled: one version row per org.
- Also: `connection_test_in` releases the writer before its outside work.

**Why each part is there**

- Releasing the writer alone opens a wrong result. A: `env.deactivate` writes the copy as inactive. B: `project.activate` commits and writes the copy as active while the environment flag is still true. A commits the flag as false. The copy says active, the system says inactive, and nothing repairs it (I from F). The version stops this.
- The pass covers a pod death after the commit, and a new database with no row. No row reads as active (F, `crates/authentication/src/authorization/project_reads.rs::read_env_inactive`), and apply writes no row (F, `crates/env/src/registry/deployment.rs::upsert_project_env_sql`).
- A lock for the whole change was not taken: control reaches the system database through a transaction pooler, and PgBouncer does not support session advisory locks in that mode.

**Timing.** The docs state it with no hard number. The host keeps an "active" answer for its cache lifetime (`revocation_seconds`, 0 to 60), and a read that started before the write can cache the old answer after it (F, `crates/authentication/src/authorization/store.rs::env_inactive`). The pass runs the databases one after another and leaves a failed one for a later pass.

**Plan steps.** Check overlapping changes to different flags, such as environment deactivation versus project activation, against the coherent effective status/version; check repair of missed/absent copies and preservation of NATS revocations. No hard revocation bound is asserted.

### 17. The old row, the key and `project_id` (slice 7 NEW-5, NEW-2, WF-01 part 2, NEW-4)

**Ruled**

- A Data change event carries primary-key columns in `key`: the new key on insert and the previous key on update/delete. Extract any supplied old key before discarding a non-FULL old image; use the unchanged new-row key only when all required key values are available there. Never invent a missing key.
- `key` holds the columns of the primary key constraint and nothing else. The reader's live-catalog lookup today also returns identity columns, but currently supplies additional trimming protection rather than an envelope `key`. The new format needs the schema-consistent PK source below, not merely a narrower live query. [D15] [D16]
- `old` starts from the full available old image only with `REPLICA IDENTITY FULL`; normal size trimming may still replace values. Otherwise `old` is absent after extracting the key from any available old tuple.
- Every model must have a primary key. A build error. Every table in the tracked apps has one (F).
- Trimming protects the primary key only. A replaced value becomes the placeholder `__wamn_nope`. There is no `unavailable` list.
- The `project_id` row check is removed (`crates/event/src/matching.rs::row_project`). The name is not reserved.

**Why trimming changed.** With full old rows PostgreSQL marks every column as key (F, PostgreSQL `proto.c::logicalrep_write_attrs`), and the reader never trims a marked column. An event over 1 MiB then had nothing to trim, and the reader stopped. One large update would stop Data change events for the whole project.

**From the re-check**

- Build this together with decision 18. For models with a history table, dropping a delete's old image while retaining `history_actor` causes its row-key lookup to fail and can feed the existing redelivery problem. Models without history return no actor before that lookup (F, `crates/plugin/src/run_store.rs::history_actor`).
- Also remove the `project_id` exemption in `crates/event/src/reader.rs::trim_message`.
- Implement slice 7 WF-01 part 2 and NEW-4 in this same trimming change: protect the selected primary key, consider old/new candidates together, and replace a candidate only when the encoded result becomes smaller. The JSON string `"__wamn_nope"` occupies 13 bytes; derive the replacement cost from its serialization rather than duplicating a magic threshold. That cost applies to the planned placeholder format, not today's remove-and-list format. [D15]
- Open contract: obtain the PK for the decoded tuple's schema version. With DEFAULT primary-key identity, use the `Relation` key flags. FULL flags every published column, while USING INDEX can identify a different key. A separate live-catalog connection does not share logical decoding's historic snapshot; narrowing today's query is insufficient across PK-changing or replacement DDL. Settle supported identity modes and coordinate any required drain/DDL constraint with DEP-02. This is a dependency of the proposed format, not evidence that today's absent `key` field is being stripped. No blanket PK/DDL ban or historical lookup service is established as necessary. [D16]
- DES-21 remains the owner's placeholder choice. A real string equal to `__wamn_nope` is an unresolved CDC wire ambiguity; this edit does not silently replace the marker or restore an `unavailable` list. [C3]
- Settle that collision contract before publishing the changed CDC format. Diagnostic body dispositions describe two fixed body fields and remain useful; they need not be deleted merely because CDC's variable column contract is still unresolved. The common marker spelling does not make CDC events and diagnostic logs one wire protocol.

**Complete the same format change, without a second protocol.**

- Define the chosen placeholder as an unavailable value in that image, including an unchanged TOAST value PostgreSQL did not transmit; it must not mean SQL NULL or prove that the column changed. Today's `unavailable` entries already do not distinguish TOAST omission from size trimming. PostgreSQL logs an old key tuple when an unchanged identity attribute has external data and flattens its key values; the review's claim that a TOASTable PK necessarily makes extraction impossible is incorrect. [D15] [D16]
- Preserve the required previous key and the new PK values on a PK-changing update, with PK protection applied consistently to retained images. If protected identity plus metadata cannot fit the publisher's actual body budget, fail explicitly without confirming past the event. Current trimming already has an over-limit refusal; preserve it rather than add fragmentation or silently drop identity. The configured broker maximum includes overhead and is not an exact JSON-body allowance. [D15]
- Retain the current INSERT/UPDATE/DELETE scope: `CDC_PUBLISH` excludes TRUNCATE, and an unexpected frame is logged and not published as a row event. Stored generated columns are currently omitted under PostgreSQL 18's default publication setting. Record whether the selected model contract needs them; any generated replica-identity column must be published for UPDATE/DELETE. Do not imply complete generated-column coverage or universally enable it without that decision. [D17]
- Coordinate producer and consumer activation and the treatment of retained old-format events. Current envelopes reject unknown fields; an old consumer cannot consume the proposed new fields. A future decoder's behavior on old records is not yet implemented. Follow the greenfield policy with an explicit retained-history treatment and deployment check, not an automatic stream purge or a permanent dual decoder by default. This is shared with decision 18, outside Part 4's preserved wire contract. [D17]

**Owner decisions 2026-12-23.** These decisions take precedence where the text above differs. Merged 2026-12-23 (`wamn-g4zid.3`).

- `key` holds the primary key columns and nothing else: the new key on insert, the previous key on update and delete.
- With `DEFAULT`, the reader uses the primary key flags in the `Relation` frame. With `FULL` or `DEFAULT` without key flags, it reads the primary key from the current catalog after each `Relation` frame. If the table has no primary key or the row lacks a key column, the reader stops and names the table. It can replay an insert made without a primary key after a migration adds one on columns in the row.
- Capture accepts the default identity and FULL. The deploy refuses `USING INDEX`. A `wamn.k` setting for FULL is not part of this work.
- `old` is on the event only with FULL.
- `__wamn_nope` in a column means that the value was not sent. It does not mean NULL or changed. A real text with the same value looks the same. This settles DES-21 and the collision contract: the ambiguity is accepted and documented.
- There is no second decoder and no migration of stored events. A message in the old format ends delivery with an error.

### 18. `history_actor` (slice 7 WF-01, NEW-6)

**Ruled.** The CDC reader puts the user on the event. `history_actor` is deleted.

- The source is one transactional `pg_logical_emit_message` in the begin batch of every host-managed guest **write** transaction, before guest SQL. It carries user, workflow depth and trace context; it replaces `wamn.causation`, dropping run/root ids. Read-only transactions emit none: transactional emission allocates an XID and would contradict the read-without-XID design. [C3]
- The reader uses the first timely message for events of that transaction, with user as `actor`. Late/second messages are ignored; a transaction without a timely message has no host-supplied actor.
- Admission copies `actor` to `invoked_by_user_id`. It runs no catalog query and no history query.
- A transaction without a usable message has no actor supplied by this mechanism. The message is a provenance convention, not proof that the host originated the transaction.
- The message limits accidental loops and records who made a change. It is not a security check: any database role may write one.
- One small metadata message adds WAL/decoding work per covered write, including writes without a current CDC consumer. That cost is unmeasured and accepted in exchange for removing history/catalog lookups and old-image dependence. Keep payload bodies out. Do not add subscriber discovery to the write path just to suppress metadata messages; ordinary implementation qualification is sufficient unless a concrete performance problem appears.
- The table `platform.tx_identity` and its two cleanup callers are gone on main (F, `services/identity-service/src/cli.rs`, `services/control/src/retention.rs`). The name stays as a composite type. `deploy/sql/record-history.sql` drops the old table when it finds one. That is migration code, against the greenfield rule.

**On main.** The `wamn.causation` message carries run, root and depth. It is written only for a write transaction that has a current run (F, `crates/event/src/lib.rs::Causation`, `crates/plugin/src/operation_transaction.rs`).

**Coupled implementation.** Scalar depth must replace the run/root-dependent representation throughout admission, durable storage, lease recovery and invocation propagation in this same change. The live DDL is `deploy/sql/project/0001_initial.sql`: its causation checks, lineage trigger and root index belong with `run_store` admission/lease decoding, the queue query, `Workload::admit`, `matching`'s depth limit and the transaction context. `decode_selected_lease` currently constructs causation only when root and depth are present; it does not itself assign zero. Removing only the message fields would leave an incompatible persistence/recovery path. Preserve the workflow's own `run_id`, leases and idempotency; removing CDC source/root identifiers does not remove execution identity. [D19]

Keep the increment convention explicit. With the current boundary, a source event at depth 15 admits a run at depth 16; lease recovery retains 16, and a subsequent event at depth 16 is refused. Cover that path without source/root identifiers in the changed message. An obsolete all-or-none SQL check or missing root must neither reject valid scalar depth nor erase it. This is a future-change integration requirement, not a demonstrated failure of the current consistently run/root-based format. [D19]

**Owner decisions 2026-12-23.** Merged 2026-12-23 (`wamn-g4zid.3`).

- The event carries `actor` and `depth`. It carries no run and no root.
- The run ID stays inside the host for logs and leases. A workflow run stores only the depth.
- Built-in Data change conditions are deleted. A workflow gets every event of its model and operations, and its input is the whole event.
- A message that can never be admitted ends delivery and logs one error with the subject and the message ID. Storage faults count toward the delivery limit in decision 25.

### 19. `user.disable` (slice 4 CP-03)

**Ruled.** One route. `user.disable` is deleted.

- `user.deactivate` removes the user from the org as today, and the project copies are written in the same call.
- If no other org has an active membership for the user, it also turns the login off in identity.
- `user.activate` turns the login back on. The user is not added again, and revoked logins do not come back. The user signs in again.
- Order rule: identity sets the login from the committed memberships at the moment it acts, under the principal lock. A late call from an earlier deactivate cannot undo a later activate.
- Given up: locking a login while the memberships stay.

**From the re-check.** Control makes no identity call in `authority_write` today. Commit membership first, reconcile identity from committed memberships under the principal lock, then project to applications. An unreachable project must not prevent login reconciliation. Return an explicit incomplete result when reconciliation/projection fails. Retrying the desired state must still reconcile identity even if membership already has that state; initial recovery uses the existing administrative retry path, with no new queue. Automatic repair is not promised by this decision. `HostOperation::UserDisable` goes with the route; reuse or remove identity's disable endpoint accordingly.

### 21. What `mgmt` carries (slice 6 WP-10)

**Ruled**

- `mgmt.<org>.<domain>` carries control administration for every environment of the org and the authorized diagnostic reader. Derive routing from declared route authority, including the explicit `log.read` branch, rather than a fixed route count. The CLI talks to `mgmt`.
- Application hosts keep sign-in, renewal and logout, and the landing page with its three member routes. No admin route is served there.
- One token audience per org, as today. Keep host-only session cookies: the application and management browser origins have separate cookie sessions. A shared token audience does not create cross-origin browser sign-in. Do not broaden Cookie Domain to restore implicit sharing. Update both discovery and proxy path mapping, and the CLI's control-origin/session reuse. Route-list mistakes remain an authority risk.
- The broad `/api/<path>` alias to control goes.
- `/oauth/callback` moves to `mgmt` with control's public origin. Each provider registration uses the new address. Since 2026-12-30 web serves the console there (decision 14).
- `mgmt` is reserved as an environment name (`crates/registry/src/env_name.rs`). Today it is a valid name, and an environment named `mgmt` would take the admin hostname.
- Residual browser trust: applications mounted under the same environment hostname share one origin and browser session. A script in one application can call sibling applications with the user's existing grants; server-side permission checks still apply. The management split isolates administration, not sibling apps. This is a deployment trust assumption, not a newly recorded owner approval. If those apps are mutually untrusted, separate application origins are required; cookie Path does not provide that isolation. App-list/default-app access is only a subset of this residual authority. [R5] [R7]

**On main.** New admin work was built on the org host: the route `env.document`, the environment projects panel, and `wamn login` with one org session (F, `services/cli/src/session/control.rs::ControlHost`). It moves with the rest.

### 22. Smaller rulings

| Item | Ruling | State |
| --- | --- | --- |
| Slice 1 AC-02 | `drain_bound_seconds` has a minimum of 10 in the schema, the Rust check and the SQL check. | Withdrawn 2026-12-10. No minimum is added in the schema, the Rust check or the SQL check. Known issue: a value under 18 is refused by the env chart during apply, with a clear message. |
| Slice 3 AC-03 | `current_role()` is the caller's active role on an HTTP call, as in a workflow. It must never be NULL for a signed-in caller. | Not built. Platform logins also bind an empty role today. |
| Slice 4 CI-01 | Remove the second row lock on a healthy OAuth token read, retaining a nonlocking active-generation check after decryption. The first lock in `prepare_refresh` and leased-refresh fencing stay. | Not built. Performance impact is unmeasured; preserve generation freshness rather than blindly deleting the recheck. |
| Slice 5 EF-09 | The S3 region and addressing style are connection parameters. The default style stays path-style. | Not built. The kind object store uses the same client. |
| Slice 5 AC-03 | A public file copy carries its real Content-Type and `Content-Disposition: attachment`. | Not built. Also stops uploaded HTML from rendering on the public host (I). |
| Slice 6 WP-04 | A Content-Security-Policy on platform UI pages only. | Not built. |
| Slice 6 WP-01 | The web proxy refuses unlisted `/password/*` paths. No browser `logout-all`. | Not built. |
| Design DES-21 | The placeholder for a missing value is `__wamn_nope`. | Merged with decision 17 on 2026-12-23. |

### 23. Control assumes one pod

**Ruled.** Each service is made correct for any pod count from one up. More than one pod is possible, never required. Each count is a chart value.

- Control: nothing may depend on the lock inside one process for order between pods. `Recreate` cannot be the only strategy. Audit the writer call sites and background loop against their database invariants; preserve existing transaction advisory locks and projection versions where they already work. Do not add a global coordinator to replace the local mutex.
- Web proxy: the configurable count is built. Review its in-process state for multiple replicas; chart parameterization alone does not establish that behavior.
- CDC reader: 0 or 1 stays. PostgreSQL allows one active reader per replication slot. The reason is written where the reader is deployed.
- Identity already runs two pods.

**On main (F).** The web proxy count is the chart value `edge.replicas`: 1 by default and 3 on GCP, spread one pod per node, with a rolling update. The chart says each pod serves any request. That was not read for two pods here (NV). The host count is the `host_pods` setting (decision 1). Still fixed numbers: identity 2, CDC reader 0 or 1 with `Recreate`.

**Changed by `wamn-der5n.39`.** The control count is the platform value `control.replicas`: 1 by default and 2 on GCP, with a rolling update that keeps the old pod until a new pod is ready. Every use of the writer and the background loop was read for two pods.

- Two permission checks depended on the lock inside one process. Each authority write now takes one transaction lock per org in PostgreSQL before it reads the permission.
- A repeated `wamn org create` changed the control password while the old pods still ran. It now keeps a password that still fits the login.
- The loop and an invitation, and the loop and a role revoke, could lock rows in opposite order. They now use the same order.

**Run with two control pods on 2027-01-01.** `smoke`, `system_failover` and `console` passed on one kind cluster at `7ea5d20ee`. The cluster had three system database instances and two pods each for control, identity, the CloudNativePG operator and the backup plugin.

- In `system_failover`, no control or identity pod restarted, and no confirmed write was lost.
- The new primary was ready 33 s after the loss. Writes failed for 46 s and sign-in for 44 s. In the run before, with one control pod, the times were 27 s, 28 s and 24 s.
- The longer time came from PostgreSQL. A commit waits for one standby, and the standby needed 22 s to follow the new primary (`wamn-der5n.39.7`).

Still open: the code of the web proxy is not read for two control pods. `system_restore` did not run again after its change to the new restore steps.

### 24. The `apps/` folder, the integration catalog, durable integration state and connection diagnostics

Owner's view: integrations are packages that wamn manages. Example apps are separate from integrations. A client building an app never has the wamn repo.

**Today (F, main)**

- `apps/` is one Cargo workspace. It holds platform components, the six palette components, the `modbus` integration type, integration packages, two example apps, the platform UI, test fixtures and `crates/guest`.
- A package's parent folder is its Cargo workspace and holds its build output (`crates/build-output/src/output.rs::package_workspace`). The lookup returns the parent folder; it does not walk up.
- About 30 places name the paths. Six xtask files name `apps/Cargo.toml`. `pnpm-workspace.yaml` has three paths.
- `rest_connector` has unit tests, no journey test and no deploy.
- Nothing installs an example app or an integration package. They are built from source and deployed like any app.

**24.1 Folders (ruled)**

```
packages/
  Cargo.toml, Cargo.lock
  crates/guest
  apps/           wamn_inventory, wamn_issue_tracker
  integrations/   modbus, netsuite, rest_connector
  guests/         ingress, workflow-service, the six palette components
  fixtures/       platform_fixture, platform_fixture_overlay,
                  rest_consumer_fixture, edge_device
web/
  platform_ui
```

- One workspace, so one build checks every integration and example app against the guest crate.
- The workspace lookup gets a real walk up to `packages/`. Build output moves to `packages/target/wamn/<name>`.
- The integration build looks in `packages/integrations/<code>` only. The test that uses the old second location moves with it.
- `pnpm-workspace.yaml` names `web/platform_ui` and the two `packages/apps/*/web` clients. The top-level `web/` folder already exists.
- `rest_connector` stays. `rest_consumer_fixture` stays because `rest_connector` composes it.
- `edge_device` stays in `fixtures/` until the edge design moves it.
- Contracts stay in `wit/`. No folder split between cloud and local.

Status, 2026-12-15: built on the branch `packages-layout` (`wamn-g7s1i`). The guests that moved to a new path inside the workspace build to new bytes. So the Modbus pin in system migration 1, the ingress pin and the edge device fixture follow them.

**24.2 Integration catalog (ruled)**

`registry.integration_type` keeps its name, its flat shape and its four rows: `http`, `gcs`, `s3`, `modbus`. One thing changes.

- A boolean `local_only` replaces `exclusive`. `modbus` is true.
- Removed: `exclusive`, `resource_key_template`, `platform.connection.resource_key`, the index `connection_resource_per_target`, the refusal `resource_in_use`, the fill-in code in control and the `resource_key` field the host carries.
- Kept: the refusal of a `local_only` connection on a cloud target, in control and at deploy (`crates/env/src/env/bindings.rs`). Its code is renamed to match.
- One connection per device is not enforced. Nothing reads the stored key, and no code takes the host lock it was made for (F).
- `docs/architecture/execution.md` still describes that lock. The text is removed.
- `http` is not renamed. One row serves cloud and local targets (F, `crates/http/src/network_policy.rs::allows`).

Status, 2026-12-15: built. Merged to main in `7a3a93224` (`wamn-brlnk`). `local_only` replaces `exclusive` in system migration 1. The resource key, its index, the refusal `resource_in_use` and the lease text are removed. The refusal code is now `local_only_connection_requires_local_target`.

**24.3 Integration state (ruled)**

The package `wamn_integration` is replaced by one platform table and two host functions.

```sql
CREATE TABLE platform.connection_state (
    connection_id uuid  NOT NULL REFERENCES platform.connection (id),
    app           text  NOT NULL CHECK (app <> ''),
    key           text  NOT NULL CHECK (key <> ''),
    value         jsonb NOT NULL,
    created_at    timestamptz NOT NULL,
    created_by    uuid NOT NULL REFERENCES platform."user" (id) ON DELETE RESTRICT,
    updated_at    timestamptz NOT NULL,
    updated_by    uuid NOT NULL REFERENCES platform."user" (id) ON DELETE RESTRICT,
    PRIMARY KEY (connection_id, app, key)
);
```

```wit
interface state {
  /// `requirement` is the connection name the package declares in wamn.k.
  read:  func(requirement: string, key: string) -> result<option<string>, state-error>;
  write: func(requirement: string, key: string, value: string) -> result<_, state-error>;
}
```

- Why (F by code, not run): `netsuite` and `rest_connector` both write the key `last_synced_at`, and the package table has no owner column. In one project database they share one row.
- The host fills in the connection and the app. A component cannot name another app's rows.
- Fill created/updated stamps using the existing current-principal stamp convention on the same transaction. The execution actor can be an existing workflow, platform or connection service principal; it need not be a human. Refuse an unbound actor. Deactivation retains principal/connection rows and associated state. Restrictive foreign keys therefore match current lifecycle behavior; physical deletion remains constrained until a delete feature defines how dependent durable state is handled. No nullable invented system actor or automatic cascade is added. [R8]
- `write` requires and joins the current guest SQL transaction on the same PostgreSQL connection, so state and application writes in **that transaction** commit or roll back together. No open transaction means refusal, not an autocommit fallback.
- This does not combine workflow nodes. Current REST consumer and finish/checkpoint nodes use separate transactions; changing this state API alone cannot make them atomic. The incomplete workflow design must decide checkpoint/retry/replay behavior. [L20]
- A new connection to the same outside account starts its sync from the beginning.
- It is called state, not setting. A setting is something an admin sets.
- Removed with the package: the pin in each consumer's `wamn.k` and the build order rule. `composes_integration` no longer exists: `crates/release/src/publish_release.rs::deploy_runtime_schema` uses the bases that each component contains.
- Remove `wamn_integration.log` after adapting its remaining append callers. It currently deduplicates delivery/record identifiers; it is not an ordinary text logger. Preserve any required delivery correctness in durable state/idempotency before deleting that mechanism. Diagnostic messages use decision 8.
- Correction: the interface belongs in `wamn:connection`, which already resolves a connection from a requirement name. `wamn:integration` serves a component bound to one connection and takes no requirement name (F, `wit/`).
- The guest-facing SQL-only alternative remains rejected: the host resolves a requirement to a connection and authenticated application. Internally, a narrow privileged platform function may perform the write on the **same guest transaction connection**, consistent with project grants. Do not grant broad platform writes or switch to a separate platform-pool transaction.
- Reuse existing invocation/transaction handles; define JSON validity and a fixed state size bound at implementation. Distinguish independent consumers with state keys inside one application/connection. This API is not a general blob store or a finalized workflow persistence design.

Status, 2026-12-15: not built. Both users of `wamn_integration`, `netsuite` and `rest_connector`, call it from workflow node code and key their writes on the workflow delivery id. The state table, the move of both users and the removal of the delivery-record table are done with the workflow work (group G).

**24.4 Connection diagnostics**

The host implements [outbound HTTP diagnostics](../architecture/execution.md#outbound-http-diagnostics), [guest blobstore diagnostics](../architecture/execution.md#guest-blobstore-diagnostics) and [signed inbound route diagnostics](../architecture/execution.md#signed-inbound-route-diagnostics).
Host service tests cover the outbound and blobstore calls. The check in a deployed host pod remains open under `wamn-6n1sb`.
Blobstore events record metadata only. For guest container operations, the declared alias is the target. Object bodies use `__wamn_nope` with disposition `object-content` regardless of the payload setting.
The common logger encodes each event on the calling thread, and one writer thread for each process writes it to stderr. The queue holds at most 64 MiB in `wamn-host` and 8 MiB in other services. A line that does not fit is dropped, counted and reported in a `log events dropped` event. At exit a service waits at most 1 second, so a longer shutdown can lose queued events. See [diagnostic logging](../architecture/execution.md#diagnostic-logging).
Diagnostics for native file routes are not built.

**Remaining capture and reading work**

Use the same connection settings, event contract and audience rules for the remaining calls.
Use the shared archive and reader in decision 8. Keep platform credential, password and recovery traffic metadata only.

- Ordinary user API calls are not automatically given this connection payload policy. They can emit ordinary application diagnostics.
- Edge and Modbus code can call the common logger. Automatic Modbus request/response capture and edge archive transport remain edge work; do not claim the Kubernetes collector already covers devices.
- Connection views select an authorized application and call `log.read` with that scope plus a connection filter, using the same `log.read` permission. A connection may serve several apps; its ID never replaces app authorization. Project-wide administrative aggregation is not required for the initial reader. Capture integration type when emitting rather than joining mutable live state during archive reads. There is no connection-specific read permission, route or expiry job.
- Retention follows actual event severity under 8.4. Tracing and diagnostics share correlation, but traces do not acquire request/response bodies as part of this work.

**Existing operational history stays.** `platform.connection_event` records activation/deactivation, credential changes, OAuth authorize/callback and token refresh. It is not this per-call diagnostic log. OAuth consults its latest refresh outcome for healthy/cooling behavior; keep that table and its routes unchanged (F, `crates/connection/src/project_connections/oauth.rs::read_token`, `deploy/sql/project/0001_initial.sql`). Safe failures may also be emitted diagnostically; the asynchronous copy does not become the state authority.

**24.5 `platform.write_log` becomes `platform.write_claim` (ruled)**

The table holds idempotency claims, not log lines. The rename is done in the same change that puts it behind platform functions (decision 13). On main the functions are built and the rename is not: the table is `platform.write_log` and each function name ends in `_write_log` (F).

**24.6 Change capture and platform tables (ruled)**

- No `platform` table is selected by the current package-model publication builder. At the December 12 baseline, membership is an explicit list of owning-package model tables whose capture is enabled; schema names also support map/grant preparation. The earlier `publication_schemas` description is superseded by this source check. [D18]
- A platform table is captured only when it is named in a list, and the list starts empty.
- Candidates if a real case appears: `platform.user` with `platform.user_role`, then `platform.file`.

**Owner ruling, 2026-12-12 (evening):** the list stands. The proposal to replace it with "platform tables are never captured" is withdrawn, because the owner may want capture on a platform table such as `platform.user`. Capture is by listing for every table, and there is no exception list (27.3). Before a platform table is listed, its columns are checked against the rule that no secret goes into an event; that check has not been made for any table (NV). Capture of a listed table starts when it is listed; earlier changes are not in the stream (I).

**24.7 Outside this audit**

- Installing example apps and integrations from the platform, and building an app outside the repo.
- An alert when a connection breaks.
- Rate limits and IP allow or deny lists for inbound routes (owner, 2026-12-10).

**24.8 Discussed and not taken**

- Top-level folders with one Cargo workspace each. `integrations/core`, `cloud` and `local`.
- Renaming the catalog, a separate protocol level, a catalog row per outside system. Renaming `http`.
- Enforcing one connection per device.
- Keeping `wamn_integration` as a package, or a state table per integration.
- A status of 400 to 499 as `error`.

### 25. Handlers for Data change and Topic in application code

**Decision of 2026-12-23.** Handlers are private `event_handler` operations with `topics` and `role`.
Written names start with the package. Use `<package>.wamn.cdc.<model>.<op>` for Data change and `<package>.<topic>` for Topic.
Wildcards are allowed only in the operation and the topic part.

**Part 1.** Data change handlers merged on 2026-12-24 (`wamn-j9zch`).

- The subject is `evt.<org>.<env>.<project>.<package>.<model>.<op>`. The package owns the model, even when apps share it.
- Data change events carry the app and user. Direct SQL has a user and no app.
- Each project has one consumer for each package, handler and topic. Apps that run the same package share it.
- The host ends delivery after 32 failed deliveries and logs one error. This includes a long database outage. Data change workflows use the same policy.

**Part 2.** Topic merged on 2026-12-25 (`wamn-u2qhh`).

- Each project and environment gets a Topic stream of 256 MiB with seven days of retention.
- The subject is `topic.<org>.<env>.<project>.<app>.<package>.<topic>`.
- Apps publish through a small WAMN call instead of the stock `jetstream.publish`.
- The call takes the full name `<package>.<topic>`. The package is the component's own or a base package composed into it. No one declares a topic.
- The body is text with at most 1,000,000 bytes. Messages of one transaction have at most 4 MiB, and a host holds at most 64 MiB.
- A read operation cannot publish.
- The host sets the app, depth, message ID and trace context.
- With a transaction, the host sends after commit and retries for 30 seconds. After a rollback or an unknown commit it does not send. Without a transaction, it sends at once and waits at most five seconds.
- `event-input` has the field `topic` for both types: the exact name without wildcards.
- A stop between commit and send can lose the message. An app that cannot lose it uses Data change.

**Handler transactions.** Merged on 2026-12-27 (`wamn-ozpbp`). What starts application code makes no difference to how it calls operations.

- A handler declares its transaction like a command. The default is `transaction = "explicit_per_input"`.
- `transaction = None` is for a handler that only calls outside systems.
- The build refuses `None` for a handler or claim command that declares SQL or has the same name as a pinned base operation. It does not look at other pinned operations.
- If base code asks for a transaction that the operation did not declare, the call fails and the host logs one error with the operation and the setting.
- An overlay whose only operation is a handler that calls a base needs no model of its own.

**Edge step 3.** Topic messages from an edge device merged on 2026-12-26 (`wamn-ycil1`). [Edge architecture](../architecture/edge.md#topic-messages) describes them.
Live request commands (`wamn-ai73r`) and the check of the stored subject against the login (`wamn-bmtuk`) merged on 2026-12-28. The socket has the name of the store file (`wamn-5n8z7`).
`wamn-35p11` closed without code. The login allows only the topics of its own device and revocation ends the connection.

### 26. Operational configuration without a product build

**Owner principle:** operational configuration is independently applied data. Changing a supported setting must not require compiling Rust, rebuilding an image or republishing a product/chart bundle. Validation and a same-image restart can be necessary. New product behavior can still require a release.

**Implementation scope:** start with database tuning, consistent value resolution and configuration-aware rollout. The previous proposal for intent provenance, attempted/resolved/succeeded revision records and values “pinned until reset” is withdrawn from the initial work. There is no live-deployment migration requirement for that machinery. Decision 26 remains outside the current PG19/CDC execution block; narrowing this plan does not start it.

#### 26.1 First deliverable: database defaults and a supported tuning input

**Name the fault that prompted this work.** Database resources can be increased without a corresponding memory/checkpoint tuning profile. Run 14 documents an initial database memory failure, an increase in the memory limit and a manual PostgreSQL configuration patch. Use the report's settings/readback as the starting fixture for its particular memory/storage profile, then validate a resource-aware default policy. The report does not establish an optimum: client step results were missing, and hardware, configuration and capture behavior changed together. The original readback files referenced by the report were not available here. [E5]

“All project databases run on PostgreSQL defaults” is too broad at current main. WAMN already sets connection/worker budgets and WAL parameters. In `wal_parameters`, the slot allowance is `max(1 GiB, volume / 16)` with no previous-value state; other WAL settings are also explicit. Memory/cache settings such as `shared_buffers`, `work_mem` and `effective_cache_size` are absent from this input/rendering path. The gap is incomplete, resource-aware tuning and an ordinary override path, not the absence of every setting. Preserve the newly ruled slot-allowance formula rather than copying Run 14's older allowance. [E2] [T3]

Add PostgreSQL tuning through the existing environment/project configuration and the system database's existing platform owner. Derive conservative memory and WAL/checkpoint defaults from memory, storage and admitted concurrency; do not scale every parameter from disk size or copy one bench profile to every database. Account for concurrent query/maintenance memory and leave room for the operating system. Expose supported overrides with the ownership rules in 26.2. Keep the authored configuration as the operator's input; show the resolved effective settings before apply. [E2] [E5] [E6]

**Existing no-build paths and remaining defects**

| Area | Source fact and required treatment |
| --- | --- |
| Platform values | An external values file already reaches Helm, followed by generated values. Preserve the input and resolve precedence before validation/application. [Q1] |
| Environment/project data | YAML already carries DB resources/storage/backups, host count, pool size and timings; `EnvFile::compile` parses data. General PostgreSQL parameters have no input. Extend this route. [Q2] [E2] |
| Configuration-only rollout | `Environment::is_current` compares only the applied bundle digest. Include the effective configuration consumed by the target. [Q5] [E2] |
| Build/UI selection | `--stamp-only` republishes a chart bundle without recompiling Rust; it does not satisfy the no-republication principle. `build-platform --cluster` also couples inclusion of UI artifacts to the GCP web bucket. Make release artifact selection independent of that deployment setting. [Q6] |
| UI runtime configuration | Platform UI and both inspected example clients already use runtime/mount-relative configuration. Preserve this for management origins and deployment domains; arbitrary authored app scripts were not proved incapable of embedding URLs. [Q10] |
| Other services | Host/control, NATS/identity/web, CDC/edge and logging have a mixture of existing inputs and literals. Extend their current owners when a concrete setting is needed; a simultaneous rewrite of every configuration surface is not a prerequisite to the database fix. [Q4] [Q7] |

#### 26.2 Resolve defaults, overrides and constraints once

Keep one authority per scope: platform values, environment/project documents and device-edge TOML. Use typed fields for values WAMN interprets and a supported upstream `parameters` map for PostgreSQL tuning. Do not mirror every PostgreSQL GUC in Rust. Unknown WAMN fields and conflicts with owned values are errors; ordinary generated defaults remain overridable where their constraints permit it.

**One resolved Helm input per chart/apply phase.** Merge release defaults, permitted explicit input and derived/generated values in Rust before validation. Pass the resulting values document without later `-f`/`--set` overrides or implicit old-value reuse. Keep Helm's packaged defaults and chart rendering; do not reimplement its dependency engine. Define omission/null/list semantics at the input boundary and qualify the relevant chart cases so admitted and rendered values agree. This closes the real precedence seam without adding a configuration service. [Q1] [Q9] [Q11]

| PostgreSQL parameter class | Contract |
| --- | --- |
| Operator-owned TLS, certificate paths, archive commands, file locations and log format, including `ssl` | Preserve CloudNativePG's ownership; refuse conflicting generic overrides. |
| CDC/authentication requirements | Preserve logical decoding and replication requirements, and password-encryption compatibility for the configured authentication. Name the dependency in a refusal. |
| Coupled capacity: connections, workers, WAL senders, autovacuum worker slots and replication slots | Resolve server limits, role limits, client pools and admission consistently. Permit supported no-build capacity inputs; refuse an independent passthrough value that contradicts that result. |
| Other supported tuning | Pass through with PostgreSQL/operator validation and documented reload/restart effects. An omitted WAMN input must not turn an upstream tuning setting into a build constant. |

These boundaries retain the operator's existing parameter ownership. The current per-connection memory estimate is a sizing policy, not proof against database OOM. [Q12] [E2] [E6]

**Existing ruling preserved:** slice 1 AC-02 remains chart-owned. The env chart checks the drain relationship; pre-apply rendering can exercise it. Do not add a competing schema/Rust/SQL minimum or reverse the December 10 ruling. [Q4]

#### 26.3 Effective configuration identity and reliable retry

Use the existing authored input, registry/operation records and success boundary. Add only the identity needed to avoid skipping a changed target:

- Resolve the configuration actually consumed by that target and hash it deterministically. Compare `(bundle_digest, effective_config_digest)` with the last successfully completed target. Skip only when they match and no pending/failed application requires reconciliation; a previous success is not proof that a partially changed cluster still matches it. Hash the effective values, including relevant defaults, rather than the raw YAML text. Scope the hash so an unrelated setting does not roll every host.
- Record success only when the affected operation succeeds. Retain existing operation failure/pending information; an attempted or desired hash is not a success marker.
- Keep project settings written before Helm as retry input where required, and preserve DEP-01's `pending_capacity` marker. Do not rename useful desired state into “applied” proof or delete its recovery purpose. On failure, retry the same coherent authored environment input, or explicitly replace it with a new target. A retry must not combine new project demand with old shared host intent. [Q8] [E2]

Current refresh can read saved project settings alongside shared host settings saved only after a successful host apply. Consequently, automatic convergence to a complete “latest accepted desired revision” is not an existing guarantee. Implement and test the narrow retry boundary with the existing configuration owner; do not promise autonomous revision convergence as part of this patch. [E2]

Retain `platform deploy` for shared resources and explicit `platform rollout` for environments. The latter is already sequential and stops at the first error; a configuration-only change must follow the same path. Shared-service changes affect users before every environment has rolled, so apply incompatible shared/env changes in compatible steps. No implicit fan-out or new rollout controller is needed. [Q5]

Do not add historical value provenance, three revision record types, automatic changed-default migration or legacy “pinned until reset” rules now. Authored inputs and release defaults define this fresh-install scope. Revisit upgrade-default policy when a concrete customer upgrade requires it; a failed apply is already a present requirement and cannot be deferred with that future feature.

#### 26.4 Change effects, ordering and acceptance

**Host count can cause a database restart; it does not always do so.** The current budget is `max_connections = max(100, H × (G + 8) + 22)`. Changing host count can change this startup-only PostgreSQL parameter. Changes that stay under the same minimum do not alter it. Run 14 records an actual host-count increase that raised the connection limit and triggered a restart. Treat this as a documented coupling and acceptance case, not a claim that every host scaling operation necessarily restarts PostgreSQL. [E2] [E5] [E6]

Keep CloudNativePG responsible for PostgreSQL reload/restart and primary/replica ordering. WAMN must wait for effective database/role capacity before raising client demand, and lower/drain client demand before tightening limits, including mixed transitions and rollout overlap. Existing `raises_limits`/`wait_for_limits` and DEP-01's pending marker are starting points; they do not implement host-first decreases. A compatible, explicitly configured database capacity headroom can avoid changing a postmaster setting on every small host adjustment; this is an option for the resolver, not another controller. [Q13] [E2]

| Initial work | Completion evidence |
| --- | --- |
| Resource-aware DB defaults and supported parameters | Run 14 profile retained as a starting fixture; small/large profiles and permitted overrides render consistently; required CDC/auth/operator constraints are refused clearly. Verify effective settings using the selected PG19 image. |
| Same-product configuration apply and hash | Same image/chart/bundle digests, changed effective setting applied; unchanged target skipped; unrelated settings do not restart unrelated resources. |
| Partial failure and capacity effects | Exercise a restart-required change, scale-up and scale-down ordering, and failure between database and host application. Reapply coherent input; verify effective limits, pending-marker recovery and success identity. |
| Build/UI separation | Track the `build-platform --cluster` bucket coupling as its own fix; reuse built UI artifacts with deployment configuration supplied at runtime. |

Use existing resolver/chart and deployment-journey tiers. No generic fault framework, universal hot reload, configuration revision service or live-database major-version upgrade path is part of this initial scope. The database fix comes first; broader settings can follow named operational needs. None of these checks was executed in this document review.

**Status, 2026-12-15**

Part 1 is built and on main (`wamn-mbhmt`). It adds the project `parameters` map, one resolved PostgreSQL map with defaults derived from memory, and refused names for the values that capture and the connection budget own. [Deployment](../operations/deployment.md) describes the input, and the [report](../operations/database-tuning-2026-12-14.md) has the kind run and the measured times.

The completion contract: after Helm, WAMN waits for the CloudNativePG Ready condition for the current Cluster generation, the Database resource and the certificates. If the role limits rise or capacity is pending, it also waits for the role limits and `max_connections`. One limit of 600 s covers these waits. WAMN does not compare running PostgreSQL settings. The Ready condition does not prove that every configuration change is complete. A later reload or restart can interrupt the remaining database work in the same apply, or occur after apply completes.

Open finding: `wamn-w7hla` (a primary restart refuses new connections for about three minutes). The owner closed `wamn-q0bwz`, `wamn-gmddn` and `wamn-0rx53` on 2026-12-28, because the restart limit below is accepted. The ordering of 26.4 is not built.

**Rollout and platform values (26.3), 2026-12-20.** `platform rollout` now sees a changed platform value. `registry.env` stores the digest of the `wamn-org-inputs` data beside the bundle digest. `env.refresh` records both in the transaction of its success event, and each step that clears one clears both. An environment is skipped only when both are equal to the current digests. The digest covers all of `wamn-org-inputs`, not only the values that one environment uses. This keeps one owner for the digest. Its cost is that each changed value refreshes every environment. Host pods restart only if the new value changes the host pod template. The digest does not cover values that stay outside `wamn-org-inputs`, such as the PostgreSQL parameters of a project, which `env apply` applies.

Hosts-first on a decrease is not built (`wamn-0wd8n`). The reason: a retry after a failed project step skips each project that the file does not name, unless the project carries the pending marker (`lifecycle.rs::validate_project_sizing`). Each marked project is checked against the host capacity in effect (decision 28, `wamn-3r37t.1`). [Deployment](../operations/deployment.md) tells the operator to scale down at low load.

#### A value that prevents a start

**Owner decision, 2026-12-19** (`wamn-fim46`). If env apply changed the PostgreSQL parameters of a project database and the database is not ready within the existing wait of 600 s, the apply undoes its change. A change of only the instances, the storage or the resources keeps the plain timeout. It returns the project release to the revision before the change and replaces the database pod that is not ready. Then it waits for the database and fails with a message. The checks before Helm stay as they are. A database that is already down when an apply starts is repaired with the [runbook](../operations/database-recovery.md), not by the apply. The [measurements](../operations/db-recovery-2026-12-19.md) show why both the rollback and the new pod are needed.

The kind journey `database_undo` passed at `4a826ef6c` with `huge_pages: "on"`. The undo took 19 s. The database then ran with the old value, and two later applies with `off` and `try` succeeded. The worker has the right to delete pods in its environment namespace for this. The log of the replaced pod is lost with the pod, and the log archive does not collect PostgreSQL logs. The message does not hold the PostgreSQL error: CloudNativePG forwards a start error as plain text from stderr, without a severity field, and the only structured FATAL records of that time are refused connections during the shutdown. A healthy start that takes longer than the wait after a parameter change is also undone.

Two or more instances are not tested, neither for the undo nor for the runbook.

**The restart race is a stated limit** (`wamn-q0bwz`, `wamn-gmddn`). The Ready condition for the current generation does not prove that no restart follows. The project schema step can thus meet a database that stops, and the apply then fails and is run again. Three applies on kind changed `shared_buffers` and restarted the primary. The schema step waited each time. Its first session opened at 199.6 s, 199.1 s and 201.1 s, after Ready at 198 s, 194 s and 194 s. A placement change was not tested. No work is planned.

#### Database restarts

A database restart is downtime. CloudNativePG 1.30.3 states that the update process "inevitably generates a downtime" for the applications (upstream `docs/src/rolling_update.md`), and WAMN does not promise more. On kind, each primary restart took about 200 s. Most of that time is the smart shutdown wait of 180 s, the default of `smartShutdownTimeout`. Nothing in this list is decided or built. Each item needs a test under real load when cluster testing resumes, and no option is chosen until those tests are done:

- a. Stop the hosts before a restart, then restart the database.
- b. Set a low `smartShutdownTimeout`.
- c. Use `primaryUpdateMethod: switchover` for two or more instances.
- d. Add a Pooler for the project database, and pause and resume it around the restart or switchover. Project databases have no Pooler today. Only the system database has one.

The finding is `wamn-w7hla`.

### 27. CDC and deployment: current rulings, findings and acceptance

**Current source:** main `4a791065669149ced1affb74073c914de40e82da`; acceptance branch `feacb641d2030c9ce7ad9809f017cf591f19dd88`. The latter now contains main and the PG19 source change. The earlier divergent-branch warning is obsolete. Neither a merge nor a source inspection proves kind acceptance. [E1]

**Rulings in force:** fix a model's capture setting at creation; keep capture for the project's lifetime; derive the allowance as `max(1 GiB, volume / 16)` with no stored earlier value; PostgreSQL 19 first, with no publication logic for PostgreSQL 18 and one run followed by a fault report; a table is captured only when it is listed, and the publication itself lists the captured tables. These rulings do not prove the corresponding implementation exists.

**Withdrawn on 2026-12-12 (evening):** the `FOR ALL TABLES` publication, classification of unlisted tables in the reader, the hold on an unknown application table, the optional exclusion list (C2) and the proposal to never capture platform tables. One point is open and is not a policy: whether the deploy-time window loses events. It is tested before anything is designed (27.3).

#### 27.1 Finding register

Resolved findings are retained here with their commits and verification limits, without separate historical narratives.

| ID | Finding | Current disposition and evidence |
| --- | --- | --- |
| CDC-01 | Two publication protocols. | Source-resolved by `7333561ff` and subsequent Part 4 removal commits: one per-message path, no atomic-batch/writer-claim protocol. [U1] |
| CDC-02 | Liveness conflicted with allowed publication/frame waits. | Source-resolved by `1167705dd`, `ab98705e1`, `9bbfd8d9b`: reader-owned publication timeout and session retry, no separate frame-progress watchdog. Integrated test source inspected; kind/load evidence pending. [U1] [U2] |
| CDC-03 | Temporary broker-history verification became a durable capture gap. | Source-resolved by removing that verifier in Part 4. Actual PostgreSQL source loss still has explicit recovery. [U1] [U2] |
| CDC-04 | A 531-record restart scan could not verify an accepted larger transaction. | Source-resolved by removal; `9bbfd8d9b` adds real 768-event replay/identity coverage instead. Test inspected, not run here. [U1] |
| CDC-05 | After a failed deploy, a table that is already in the publication was removed from it when it had lost its replica identity. Capture for that table then stopped without any report. | Fixed by `5d57a4bd9`. A failed deploy never removes a published table. Only a new table that is not valid is left out. The deploy error names each published table without a usable replica identity. Tested on a PostgreSQL container, no kind run for this alone. |
| DEP-01 | Selected projects applied directly and again during refresh. | Source-resolved by `08b9ea03b`; `de47ebc31` adds partial-failure `pending_capacity` retry. One affected-project pass and its rollout assertions are present. Execution evidence remains pending. [U3] [E3] |
| DEP-02 | Per-package capture updates replay project deployment and can tear down the position on intermediate empty selection. A new table is created before the publication lists it. | Source-resolved on main at `34cf410d9`; the closing journeys passed except inventory (Plan of work, group A). The window is a stated rule, not a defect (27.3). [D6] [T4] |
| PA-01 | Reader causes and throttle sampling failures were discarded. | Source-resolved: reader commits `76204bd26` / `75ead0eed`; sampler `56218a4c5` / `895f1d547`, associated with `wamn-7aqxo.11`. Reporting/tests inspected; execution and live bead status not established. [T1] |
| PA-02 | Docs advertised unavailable workflow input `event.identity`. | Source-resolved by `76204bd26`, associated with `wamn-7aqxo.12`; no workflow-format implementation was needed. [T1] |
| RET-01 | Consumer delivery is bounded by stream byte/age retention, even before acknowledgement. | Confirmed configuration/semantics; realized loss and supported consumer lag unmeasured. Make the delivery boundary consistent in docs and qualify it; no workflow redesign is authorized. See 27.2. [E4] |
| DEP-03 | Prior-release upgrade failures and missing qualification of a genuine platform-release transition. | Run 14 documents failures; current apply/retry journeys exist but do not prove a prior-platform-to-new-platform upgrade. Track the reported defects against current fixes and a meaningful upgrade case. See 27.4. Greenfield holds until the first production install. Then the migrations freeze, changes are appended as new numbered migrations, and the upgrade test is built (`wamn-der5n.28`). [E3] [E5] |
| PG19 | Fresh system/project database qualification. | Image/codegen preparation committed as `3367cacd3`, merged into acceptance by `5940946e9`; `feacb641d` refreshes describe inputs. Main still pins PG18.7. Recorded build/unit/describe checks exist; deployed PG19 acceptance is not established. [E1] |
| Operator | CNPG 1.30.3 acceptance and chart-version label. | Acceptance retains chart 0.29.2 with the 1.30.3 image. The reported P4 bead `wamn-ifrdr` remains an evidence/label item; no new bead status or retained-log exposure assessment is claimed. [U7] [E1] |
| FS-01 | Clearing a container reads every name into memory before it deletes (`crates/blobstore/src/store.rs`, `clear` calls `collect_keys(usize::MAX)`). | Open, P3, `wamn-0w8yb`. Delete in batches. Keep confinement and the authorization of each delete. |

Do not re-ticket removed mechanisms. Close against the relevant fix/removal commit and actual verification; a reported test count or passive bead export is not the kind/load result.

#### 27.2 Delivery and retention contract

Preserve the implemented rule: each publish operation sends one event with a stable source position and receives its acknowledgement; publication can be concurrent and arrival unordered. PostgreSQL confirmation advances only through the acknowledged prefix of earlier required events/commits. Keep timeline-aware identity, bounded in-flight work, safe feedback and cancellation. This source-confirmation rule is not an ordering guarantee for consumers. Source loss is reported and repaired explicitly; never reset a position silently. [U1] [U2]

**RET-01 — the stream is not a durable backlog without a bound.** The source stream uses `Limits` retention, `DiscardOld`, a 256 MiB byte cap and a seven-day age cap. Whichever limit is reached can remove older events independently of consumer acknowledgement. A consumer sufficiently behind the publisher can therefore lose events before admission, even though JetStream acknowledged publication and PostgreSQL has already confirmed that source prefix. Existing consumer acknowledgement/durable-run code does not make the stream retain those events. This is a consequence of the configured contract, not a claim of observed loss in WAMN. [E4]

The architecture documentation already says “at-least-once within retention limits”; make other summaries equally precise. Seven days is a maximum age, not a guaranteed seven-day recovery window under the byte cap. An already admitted durable workflow run remains separate from its source-stream record; this finding does not say admitted runs disappear. No inspected overflow/expiry test establishes the useful consumer-lag window. [E4]

**Minimum response:** document the supported lag/replay boundary, measure backlog/age against the configured limits, and exercise a lagging durable consumer against retention in existing broker tests. Choose capacity from a demonstrated bound if needed. Keeping bounded retention is a valid initial choice; lossless arbitrary-duration consumer backlog would be a separate architectural requirement. Do not restore ordering machinery, add an archive/replay service or change workflow code as an incidental fix. [E4]

#### 27.3 DEP-02: the publication lists the captured tables

**Rulings of 2026-12-12 (evening).**

- A table is captured only when it is listed. That holds for platform tables too (24.6). There is no exception list.
- The PostgreSQL publication itself lists the captured tables, so PostgreSQL sends nothing for any other table. The reason is cost: with `FOR ALL TABLES` the database decodes and sends every write, and the reader throws most of it away. This reverses the `FOR ALL TABLES` direction recorded earlier the same day. Main already publishes a table list (F, `deploy/charts/project/templates/publication.yaml`).
- Withdrawn with it: classification of unlisted tables in the reader, the hold on an unknown application table, drop-and-count, and the optional exclusion list (C2).
- Still ruled: a model's capture setting is fixed at creation. The publication, the position and the reader live for the project's life. A deploy, a failure, an interruption or an empty list does not remove them.
- PostgreSQL 19 stays the database release. DEP-02 no longer depends on a PostgreSQL 19 feature.

**What is left of DEP-02** (F at main `4a7910656`):

1. `crates/env/src/env/operation.rs::apply_sql` updates capture and applies the project chart again once for each package of a deploy.
2. An empty table list removes the reader and the position (`crates/env/src/env/release.rs::update_capture`, `prepare_capture`).
3. The window. The migration creates the table and commits. The publication is updated after, and the new workloads are applied after that (F, `apply_sql`). The workloads already running stay active through the window. A migration can change a function or add a trigger that they use, and their writes can then reach the new table before the publication lists it (I; not reproduced).
4. The charts also remove capture on an empty list: `deploy/charts/project/templates/publication.yaml` renders the Publication only when the list has a table, and `cdc-reader.yaml` requires `.Values.publication.tables` (F). Deleting the Rust teardown alone does not give capture for the project's life.

**The window: tested, then ruled (2026-12-13).** The test on kind showed: a write after the deploy returns has an event; a write between the migration and the publication update has none; a row the migration itself writes has none. A migration that writes an existing captured table is not affected, because that table is already listed (I).

The owner ruled that this needs no design. A new table is empty. The loss needs a migration that fills a table it has just created, and that is a matter of order for the developer. The rule, for `docs/application-schema-changes.md`: rows that a migration writes into a table it creates in the same deploy are not events; seed such a table after the deploy, through the application's routes or in a later deploy. Adding the table to the publication inside the migration's transaction was considered and not taken.

**The build (step A6), done.** One capture update for a deploy, not one for each package. A project gets its publication, position and reader when it is created, with an empty list; PostgreSQL allows an empty publication. No removal of the reader or the position on an empty list, in Rust or in the charts. Acceptance case: a project that starts empty has all three; its first captured model uses that same capture; a list that becomes empty removes nothing. A later change of a model's capture setting is refused; keep the model declaration, the package validation and the refused-write trigger. Every listed table has a replica identity. TRUNCATE stays unpublished. Package-owned model maps and CDC grants stay current. Report the removal commits and every test changed for the new contract. The point where capture starts is ruled above and is not changed. [T4] [T5] [T6] [T8]

#### 27.4 Live upgrades: actual evidence and the missing test

“No test upgrades a live environment” is too broad. The current rollout journey changes an existing environment, verifies selected/unselected project behavior and shared capacity, injects a post-Helm setup failure and retries. The inventory journey upgrades an installed application package. These are useful tests. They are not a genuine previous-platform-release to next-platform-release transition, and the selected capacity change stays below the minimum connection-budget threshold, so it does not prove a PostgreSQL restart-required transition. [E3]

Run 14's prior-release report names concrete upgrade trouble: stale desired storage conflicting with a manual resize; host-capacity change triggering a database restart that outlasted apply waits; the now-removed broker-history verifier refusing an otherwise usable source position; and a Deployment retaining a reference to a removed ServiceAccount. Later memory-change attempts also encountered database shutdown and source invalidation. The report supports these as historical observations, not proof that all remain on current main. Its original operation/log files were not available here; some operation-ID matching is explicitly NV. [E5]

Track the report's existing `wamn-zracf.12`–`.16` upgrade/wait/coupling/ServiceAccount/test items and `wamn-ejmgg` tuning item rather than invent duplicate work. Verify each against its present fix or retained gap. The verifier failure is already resolved by removal in 27.1. Host-count/database restart coupling belongs to 26.4; repetition of the same mechanism is not a new defect.

When a platform-release upgrade is claimed, exercise an existing environment with populated data, its position and retained resources across that release transition, including a restart-required configuration and interruption/retry. Verify useful progress, readiness, retained object cleanup and absence of unrequested source reset. This is a focused journey requirement, not a new deployment framework. It does not change the separate ruling that C1 builds no existing-database PG18-to-PG19 major-version migration path. [E3] [E5]

Baseline (owner decision 2026-12-19, `wamn-der5n.28`). Greenfield holds until the first production install. Then the migrations are frozen, changes are appended as new numbered migrations, and the prior-release upgrade test is built.

#### 27.5 Throttle and operator acceptance

Keep the request-path/host-admin scope; workflows remain outside the throttle and this implementation block. `unreserved` refuses writes within that scope; `lost` allows them while the reader stands and reports the source failure. A lossless-capture claim cannot cover writes deliberately accepted during that gap. The production allowance is the newly ruled formula without previous-value storage. [T1] [T3]

Retain the accepted qualification corrections:

- Exercise real safe-WAL headroom. A disposable smaller slot allowance alone does not defeat a larger `wal_keep_size`; do not describe it as a calibrated pressure test.
- Accept usable `reserved` or `extended`; fail on `unreserved`, `lost` or invalidation during the preservation test. Track pod identity/restarts separately from the deliberate stop/start case.
- Stopping the reader does not stale the independent PostgreSQL sampler. Pressure refusal and sampler failure/staleness/recovery need distinct observations.
- Verify every accepted test write and confirmation through the finite workload's final commit. Exact zero `current_lsn - restart_lsn` is not a count of pending events. Report retained WAL, allowance/headroom, publish rate and refusal share with an explicit denominator. [T3] [T8]

For the operator acceptance, report whether retained logs could contain a password verifier, with version/operation, location/time scope and confidence only. Do not reproduce credential material or parameter/row values. The CNPG security release identifies affected logging behavior; it does not establish WAMN exposure. The chart/image label mismatch is still tracked separately from acceptance. [T7] [U7]

#### 27.6 Current sequence and stop boundary

The order is owned by "Plan of work", group A: the PostgreSQL 19 run (once, to the end, no stop at a red, no fix, one fault table), the owner's ruling on each fault, the merge to main, the throttle test under load, the capture window test, then the rest of DEP-02. After that the agent stops and reports the fix and removal commits, the actual test outcomes, the tests deleted or rewritten with their reasons, and the state of every open bead in one table. The earlier three-tries and stop-at-first-red instructions are withdrawn. Nothing here starts Decision 26, changes workflows, patches an upstream crate or does GKE or GCP work.

Decisions 17 and 18 cover the event format. Decision 25 covers handlers. No new ordering promise or stale-event-suppression service is introduced. This review changes the audit only; it sends no implementation handoff and runs no build, test or cluster operation.

### 28. Audit fixes 1 (`wamn-3r37t`)

Owner decisions of 2026-12-18, built on branch `audit-fixes-1`.

- Sizing (`wamn-3r37t.1`). Env apply checks the database memory of every selected project, and of every project kept for pending capacity, against the host capacity in effect, also when host sizing is unchanged. The refresh path checks the saved database memory of active projects against the same capacity. Application deploy and schema apply check the saved database memory of their project before any database change. Pause, stop and recovery do not check. One pure check owns the rule.
- Logging write (`wamn-3r37t.2`). A `connection.write` that changes only `log_level` or `log_payload` updates those two columns under the same lock. The active generation and the pending authorizations stay. A write that also changes parameters advances the generation and removes the pending authorizations.
- Signed inbound (`wamn-3r37t.3`). There is one credential form, the `{"secret"}` form that `connection.write` stores. The inbound authenticator requires the resolved connection to be HTTP with HMAC and uses its parsed authentication parameters. The nested form is deleted. Release admission treats a signature route as a route with no caller (`attachment.rs::has_no_caller`, `publish_release.rs::refuse_anonymous_reach`). The runtime returns the connection's active service principal with its grants (`route_authentication.rs::authenticate`). Package authoring cannot declare a signature policy (`manifest.rs::RoutesDeclaration`, `attachment.rs::RouteAuthModes`, `publication.rs::emit_package_publication`, `build_verbs.rs::BuildArgs`). These facts are reported, not changed (`wamn-3r37t.5`).
- Signed inbound, owner decision 2026-12-20 (`wamn-3r37t.5`). A signed route acts as the service principal of its connection, with the grants of that principal. Admission and authoring follow the runtime. This is built with the integration work, not now. Until then, no package can declare a signed route, and admission stays as it is. Known limit: the signature covers only the body. A repeated request repeats the write unless the operation is idempotent.
- Signed inbound, owner decision 2026-12-30 (`wamn-3r37t.5`). This waits until there is a specific sender. Reason: a signed route accepts only the wamn input list and one signature format, and a sender that we write can use a service token. A real design needs raw bodies, the signature format of the sender, and protection against repeated deliveries.
- Replaced table (`wamn-3r37t.4`). Every path that submits publication members uses one selection, not a saved list. The selection is the declared captured models whose current relation has a committed mapping, plus the current members whose relation has a row in the entity map. A current member with no entity map row is not kept. The paths are schema apply, refresh, capture-gap recovery and reader restart, stop, pause and retain. The old mappings that pending WAL needs stay.
- Schema move (`wamn-3r37t.4`). A relation that has a row in the entity map or in the exclusion map cannot change schema. After the migrations of a release, one query checks every live relation that has a row in any entity map or exclusion map of the database, also a relation of another package or of a model that left the manifest. If the relation is in a schema other than that map's schema, map reconciliation refuses with a typed error that names the relation and the map's schema. The check before migrations refuses it with the same error when a release declares the model in another schema while the mapped relation still exists. The per-model database checks stay per model, because one query for them would add code. After a refused release whose migration moved a published table, that table is not kept as a member until a corrected release moves it back.
- Rollback (`wamn-3r37t.7`). Before project recovery rolls back a pending Helm release, it reads the table list of the target revision. If the current relation of a listed table has no row in the entity map of its schema, recovery refuses and says that a corrected release must be applied first. The reader pause recovery runs the same check and still keeps unfinished runs. A rollback can remove any member that the target revision does not list, and that is allowed. The submit that follows recovery adds the member again. Capture of a table that a release adds starts when that release's apply completes. An interrupted recovery leaves the member out until the next operation on the project.
- Empty selection (`wamn-3r37t.4`). When the selection is empty, the chart renders no Publication object, and CloudNativePG keeps the members because the reclaim policy is retain. The SQL step that creates the publication then removes the leftover members with the capture login, under the lifecycle lock. The publication, the replication slot and the reader stay. With a non-empty list, CloudNativePG sets the members.
- Map rows (`wamn-3r37t.4`). The relation of a captured model has its row in the entity map, and the relation of an excluded model has its row in the exclusion map. A row stays while its relation lives, also when its model leaves the manifest, and goes only when the relation is gone. Capture is checked by relation identity against those rows: before migrations by the current table, and after migrations in map reconciliation, so a rename cannot pass. Both refuse with the typed capture error. A retried release that created its tables passes, and a removed model can return with its old capture setting. The publication-membership check stays. An excluded model installed before this change has its relation in the entity map, so its next apply is refused. Under the greenfield decision, every cluster is installed fresh.
- Trust (owner decision 2026-12-19). Package SQL inside one project is trusted (decision 13). The platform guarantees that the publication takes only relations with a committed mapping. It also guarantees that the reader stops with a clear error when the state is wrong. It does not guard every sequence of migrations and interrupted operations.

Known limits (`wamn-3r37t.8`):

- The empty-publication cleanup can fail for a table in a schema that the capture login cannot use.
- Reader restart and capture-gap recovery skip the empty-publication cleanup.
- A refused schema move across packages must be repaired by hand before the next apply.
- After a rename plus a new table with the old name, a rollback of a pending release removes the renamed table from the publication until the next submit.

### 29. Stream retention and screen updates (`wamn-k42s9`)

Owner decisions of 2026-12-26. Part 1, the retention setting and the screens that follow Data change, and part 2, topics on screens (`wamn-k42s9.7`), both merged on 2026-12-27.

- The Data change stream and the topic stream of a project have a retention setting. The default for both is none. The audit is in the PostgreSQL record history, not in NATS.
- With none, NATS keeps a message only until each interested consumer is done with it. The limits of 7 days and 256 MiB stay for messages that still wait. With a number of days, that number is the maximum age, and the same 256 MiB apply.
- Environment apply changes an existing stream in place, in both directions. It never recreates a stream.
- The browser hears about changes over server-sent events from the app host.
- For Data change, the event says only which query changed. The browser reads the query again on its normal route, so joins and permissions stay on the server.
- For topics (part 2), the event carries the message, and a screen gets only new messages. The app declares the topic in `wamn.k`, and roles get permission for it.

Part 1 as built:

- `event_retention` sets both streams of a project. The value is none or 1 to 99999 days.
- The build lists the tables that each query reads in `read_tables`. It knows only the SQL that the package declares (`wamn-13zv0`). It writes no list if a statement or a view calls a function or an operator from outside `pg_catalog`.
- Deploy turns the tables into `read-models` in `wamn.app`. The history table of a logged model counts as that model. If one table is not captured, the host does not follow the query.
- The host serves `GET /<project>/<app>/api/updates`. Queries on a host pod share one Data change consumer per project. A lost event ends the affected streams, and the browser reads again.
- The web server limits the open streams with `edge.maxStreams`.
- `createUpdates` in `web/runtime` holds one stream for each tab. It reads a query that the host does not follow every 10 seconds while the tab is visible.
- The issue tracker uses it. The tracker journey on kind follows a change from the commit to the stream (`wamn-k42s9.8`).

Part 2 as built:

- `manifest.ScreenTopic` defines a permission that roles can receive. The web client includes its reference.
- A separate consumer delivers new topic messages to the same browser stream as query updates.
- `followTopic` selects apps or devices and reports messages and connection changes.

[Screen updates](../architecture/platform-services.md#screen-updates) describes the current behavior.

Known limits:

- `inventory.history`, `inventory.trace` and `inventory.transaction` are read every 10 seconds, because the package excludes `inv_trx` and `inv_trx_line` from capture.
- The default Google load balancer ends a stream after 30 seconds (`wamn-vz7sy`).
- The consumer of a removed handler stays for up to 7 days. Owner decision 2026-12-30: the wait stays, because it keeps the messages of a handler that a rollback brings back (`wamn-jzz6h`, closed).
- A view over a materialized view counts only the tables below it (`wamn-k42s9.9`).

## What the workflow and edge work get from this audit

- Decision 17: every Data change event has a `key`, and every model has a primary key.
- Decision 18: one transaction message carries the user, the workflow depth and the trace context.
- Decision 8: one diagnostic interface/envelope; workflows log as application code does. Cluster collection is specified; edge transport is separate. Neither is workflow state.
- Decision 24.2: `local_only` on the catalog row says where an integration runs.
- Decision 24.4: connection diagnostics share the archive/reader. Text bodies are bounded; binary bodies are omitted with an explicit reason, not obligatorily converted to text on the edge.
- Decision 24.6: a platform table is captured only when named.

## Action list

**Order.** "Plan of work" owns the order of everything below. The tables here keep the detail of each piece of work.

**Ticketing status.** Section 27.1 is the single CDC/deployment finding register. Do not re-ticket source-resolved mechanisms. Current capture rulings are in 27.3, acceptance in 27.5, retention in 27.2, and historical upgrade evidence in 27.4. The order of all work is in "Plan of work". No capture policy is pending; 24.6 stands. This update creates no tickets and claims no completed cluster or collector qualification.

This is the implementation plan, not authorization to deploy or run a cluster experiment. Updating this document makes no code changes. Connections and logging retain their shared plan; the following correctness work, including the CDC/deployment follow-up, takes precedence for release readiness. Independent producer/collector development may proceed in parallel, without treating logging as a prerequisite to fixing these defects.

**Correctness and recovery first**

| Item | Required sequencing / completion |
| --- | --- |
| System database backup | See [group E](#e-cloud-and-production-carried-in-epic-7-wamn-der5n). System setup advances both versions. Check project status and disabled users before traffic resumes. |
| PG19 and Part A/DEP-01 acceptance | Source fixes and PG19 image preparation are in the combined acceptance candidate. Qualify the exact head; complete the retained journey/throttle obligations and record actual outcomes. PG19 must pass before new publication work. [E1] |
| Capture for the project's life, DEP-02 | Run the capture window test, then build the rest of 27.3 (Plan of work, steps A5 and A6); keep map and grant ownership. No exclusion list. |
| Consumer retention boundary, RET-01 | Align delivery language with the configured byte/age limits and qualify a lagging consumer. No workflow implementation change or new replay service is authorized by this finding. [E4] |
| Prior-release upgrade coverage, DEP-03 | Reconcile Run 14 findings with present fixes and a real platform-release transition case. Reuse existing beads/tests; do not infer a current failure from the old report. [E3] [E5] |
| Management origin, Decision 21 / WP-10 | Complete authority routing and host-only cookie separation before exposing the diagnostic reader on the management origin. State the remaining sibling-app trust assumption. |
| Renewal grace, Decision 4 / WP-02 | Apply the fixed-window correction and focused family-revocation checks early; it does not depend on archival work. |
| SigV4 header validation, CI-06 / AC-03 | Fix validation order and repeated-header preservation early. Panic propagation beyond the signer remains unverified. |
| Registry retention | Read the actual policy for each named repository and verify retention of required deployment digests before changing tag/cleanup policy. The ambiguous documentation is not a live-policy observation. |

These are source-supported release concerns, not evidence that every listed failure has occurred in production. Archive deployment is not globally blocked on an unrelated registry-policy decision; its reader is blocked on its actual authority/resource prerequisites.

**Explicit scope deferral.** Decisions 17/18's old-image, `project_id`, trimming and depth-persistence findings remain separate from Part 4's preserved format. Group A of "Plan of work" stops after the rest of DEP-02; it does not start Decision 26 or workflow changes. The remaining format issues are not accepted as a permanent contract. [D15] [D19] [U1]

**Connections and logging: primary work**

| Order | Deliverable | Completion boundary |
| --- | --- | --- |
| 1 | Shared emission | See [8.6](#86-implementation-order-and-acceptance) for status and acceptance checks. |
| 2 | Connection settings and shared emission (24.4) | Existing call owners emit bounded safe diagnostics; no SQL call-log migration, SQL append transaction or dedicated log API. Can proceed alongside collection. |
| 3 | Thin stock collector deployment and existing-store provisioning | Qualify actual gzip JSON-lines output, metadata credentials, scoped GET/LIST and lifecycle behavior; disable duplicate OTLP logs for each migrated service only after its collection works. |
| 4 | One bounded `log.read` reader and `log.read` authorization | Application/workflow/connection filters use the same route; management-origin separation, permission checks and qualified child-process/resource limits are prerequisites. |
| 5 | Existing workflow message call sites and operational docs | Shared logger and established correlation only; no dependency on finalizing workflow state design. |

Keep durable-state cleanup separate: integration state API, safe removal of old integration append callers and the `write_claim` rename retain their transactional contracts. Full workflow persistence/replay decisions remain incomplete.

**Needs no decision**

| Where | Changes |
| --- | --- |
| Host | Slice 1: PC-01 (delete the wait), AC-04. Slice 3: DS-01, DS-03. Slice 4: CI-06 with AC-03, CI-03, CI-07, AC-05 part 1. Slice 5: EF-07, EF-08, EF-10, NEW-3, AC-02. |
| Control | Slice 4: CP-01 (`connection_test_in`), NEW-1, NEW-3. |
| Identity | Slice 4: NEW-2, AC-05 part 2. |
| Web proxy | Slice 6: WP-03, WP-08. |
| CDC reader and host | Preserve source-fixed reporting and confirmation. Complete acceptance and the ruled DEP-02 work in 27.3; no replacement history verifier. |
| CLI and build tooling | Slice 2: AC-07, DT-07, DT-04, AC-02. Slice 6: AC-02, AC-01. Track `build-platform --cluster` UI/bucket decoupling with Decision 26; it is not erased by narrowing 26.3. |
| Docs and charts | Slice 1: AC-06. Slice 2: NEW-4. PA-02 is source-fixed by `76204bd26`; no workflow-format change is needed for it. |

The images to rebuild come from the crates each change touches. `wamn-http` is in host and control. `wamn-key` and `wamn-envelope` are in host, control and identity (F, each service's `Cargo.toml`).

**Ruled**

Section 27 records the capture rulings as well as the no-ordering ruling. Implementation and acceptance remain open. 24.6 stands by owner ruling.

| Decision | Findings | Still open |
| --- | --- | --- |
| 1 | Slice 1 PC-01, PC-02, NEW-1, V-1, V-2 | The cluster test and the three points ruled on its results. |
| 4 | Slice 6 WP-02 | None. |
| 5 | Slice 6 WP-05 | None. |
| 6 | Slice 2 AC-08, NEW-1, NEW-2, NEW-3, V-1 | None. |
| 7 | Slice 2 DT-05 | None. |
| 8 | Unified diagnostics, slice 2 DT-08 and connection/workflow messages | Adapter/reader implementation; real-image JSON-lines, encoded-size, IAM and resource qualification. Runtime output hooks are verified in source. |
| 9 | Slice 2 DT-06, NEW-4 | A separate repository for the build cache (`wamn-8aaue`), then the GCP change. |
| 10 | Slice 3 DS-09, slice 5 NEW-2 | None. |
| 11 | Slice 3 DS-04 | None. |
| 12 | Slice 3 DS-05, V-2 | None. |
| 13 | Slice 3 NEW-1, V-1 | None. |
| 14 | Slice 4 CP-02 and OAuth completion | None. Decided 2026-12-30: the console session is the binding. |
| 15 | Slice 4 CI-08, V-1; slice 6 NEW-1 | None. |
| 16 | Slice 4 CP-01 | None. |
| 17 | Slice 7 NEW-5, NEW-2, WF-01 part 2, NEW-4 | None. Decided 2026-12-23 and merged with 18 on 2026-12-23. |
| 18 | Slice 7 WF-01 part 1, NEW-6 | None. Decided 2026-12-23 and merged with 17 on 2026-12-23. |
| 19 | Slice 4 CP-03 | None. |
| 21 | Slice 6 WP-10, V-1 | Confirm whether apps sharing an environment hostname are mutually trusted; separate app origins are outside this admin-origin fix. |
| 22 | Small items | None. |
| 23 | Added in the walk | A read of control and the web proxy for two pods. |
| 24 | Integration structure/state and connection diagnostics | Shared logging replaces SQL logging. Preserve transactional state. The 24.6 platform-table list stands (owner, 2026-12-12). |
| 25 | Decided 2026-12-23 | Data change handlers merged 2026-12-24 (`wamn-j9zch`). Topic merged 2026-12-25 (`wamn-u2qhh`). Handler transactions merged 2026-12-27 (`wamn-ozpbp`). |
| 26 | Operational configuration independent of product builds | Initial scope: DB tuning/input, one consistent resolution, effective config hash and reliable retry. Revision/provenance machinery deferred. Remains outside the current PG19/CDC block. |
| 27 | CDC ordering dropped; capture by listed tables in the publication, a fixed capture setting, capture for the project's life and PostgreSQL 19 first are settled | Group A of "Plan of work": the run, the owner's ruling on its faults, the capture window test, then the rest of DEP-02; stop and report. No PG18 publication work, new revision framework or workflow change. |

**Other ready work**

| Change | Waits on |
| --- | --- |
| Slice 3 AC-03: the HTTP path binds the caller's active role | Nothing. The caller settings it waited on are built. |

**Known issue, no work**

- Slice 1 AC-02: a `drain_bound_seconds` under 18 passes the schema and is refused by the env chart during apply. Ruled 2026-12-10: not everything is constrained in the schema.

## No evidence found

These items have no demonstrated WAMN workload impact in this source review, or remain accepted tradeoffs. Their source mechanisms may still be real. None carries optimization work unless explicitly ruled; absence of a reproduced failure is not an invariant proof.

| Item | Claim | What was found |
| --- | --- | --- |
| Slice 1 PC-03 | An environment variable is set after threads start. | A general hazard that the Rust docs for `std::env::set_var` describe. No wamn failure. Free to fix: `main` already sets other variables before the runtime starts. |
| Slice 1 AC-01 | `component_id` is overwritten and not restored in `finish_read`. | No failing case found. |
| Slice 1 AC-05 | `/wamn_control` waits on file route setup. | Matters only if that setup fails. |
| Slice 2 AC-03 | A predictable `/tmp` name for the KCL module. | Two live processes cannot clash. A clash needs a directory left by a killed process whose pid was reused. |
| Slice 3 DS-06 | `authorize_entry` does not tie the attachment to the operation. | Reach depends on slice 3 V-1. No effect at run time shown. |
| Slice 3 AC-01 | GET input is parsed more than once. | CPU on small inputs. |
| Slice 4 CI-01 | A healthy token read takes the row lock twice. | Both locks exist; contention and latency impact were not measured. The narrow change in decision 22 preserves the generation recheck. |
| Slice 4 CI-02 | Decrypt removes the cached key while it unseals. | Concurrent misses can each unwrap; there is no one-extra-call bound or single-flight coalescing. Frequency/cost is unmeasured. No cache redesign is mandated here. |
| Slice 4 CI-05 | Admission deletes expired rows while it holds the global rate-limit row. | The sweeps also run on denied requests. Added lock/write cost is real; workload impact and a material need to change it were not measured. |
| Slice 4 AC-01 | The JSON Schema subset ignores unknown keywords. | Only if a platform integration type uses one. None does. |
| Slice 4 AC-02 part 2 | Tokens sit in a plain `String`. | Tidiness. |
| Slice 4 AC-04 | The key set and readiness share one connection. | A tradeoff, not a defect. |
| Slice 5 AC-03 | Public copies carry no Content-Type. | Provider default types were not verified. Explicit content metadata remains ruled in decision 22. |
| Slice 6 WP-04 | No Content-Security-Policy. | No injection point found. Ruled anyway in decision 22. |
| Slice 7 WF-01 part 1 | `history_actor` fails on the placeholder. | The placeholder does not exist yet. Decision 18 deletes `history_actor`. |
| Slice 7 NEW-6 | `history_actor` runs up to four queries per admission. | Cost only. Decision 18 removes it. |

## Not verified

Nothing was run. Nothing above rests on these unless it says so.

**Cluster behaviour**

- Every timing for a host stop, endpoint removal and replacement.
- That the operator keeps a not-ready host's address listed, and that it can still choose a draining host (slice 1 NEW-1, V-2).
- That the cluster proxy picks an endpoint evenly per connection.
- How long a returning host takes to get the current release.
- Whether a PodDisruptionBudget alone is enough for two hosts.
- Actual WAMN CDC restart timing, recovery behavior and retained WAL during interruption. The chart's liveness wiring and Kubernetes' general restart behavior are source-established in section 27; they are not a live qualification.
- Deployed confirmation of DEP-01's single-pass/retry assertions, the remaining empty-selection continuity effects before DEP-02, and the consumer retention boundary under load. Source fixes and configured loss conditions are distinguished in section 27.
- PG19 fresh system/project database acceptance and a genuine platform-release upgrade on the current candidate. Run 14 is a historical report; its faults are not new reproductions. [E1] [E5]

**Could not be run**

- Any build, any `pg_query` parse, any KCL run. Every SQL analysis case was traced by reading.
- The unit, PostgreSQL/JetStream and deployment journey tests cited in section 27. Their source was inspected; none was executed for this review.
- The blobstore key defect on a real bucket.
- The live tag setting of the wamn-dev registry.
- That two integrations share one `last_synced_at` row (decision 24.3). Read from code.

**Not traced to the end**

- Whether the signing panic (slice 4 CI-06) can stop the host process.
- Whether the host would link `wamn:operation` into a hand-built application member (slice 3 V-1, DS-06).
- Runtime source shows inherited streams and missing application logging bindings today. New P2/P3 capture, trusted scope and guest logging still require implementation and execution checks (decision 8).
- Whether a log event carries the trace id of its request, and whether a guest panic message survives the new streams (decision 8).
- The web proxy's in-process state, read for two pods (decision 23).
- Which line of the env chart README is stale (slice 1 K8s-Prod).
- Check early refusals and partial responses for the remaining connection diagnostics in decision 24.4.

**Seen in the re-check, not checked**

- The host computes its own minimum for `drain_bound_seconds`, which can differ from the chart's.
- `nodeRoles` is a platform chart value, not environment data.
- `docs/operations/gcp.md` names mutable `wamn`, then immutable `wamn-kind`, followed by an ambiguous “Its” seven-day `ANY` cleanup policy. The exact repository and live configuration remain unverified. Google excludes immutable tagged artifacts from cleanup deletion; untagged or mutable artifacts still need the deployment-retention check. Enabling immutable tags does not create the claimed automatic tagged-image deletion conflict. [R9]
- `crates/observability/src/lib.rs` says it serves the edge device, but `services/edge/src/main.rs` installs its own subscriber with no OTLP export.
- `crates/app/src/native_routes.rs::http_result` answers 503 for a caller attachment mismatch.
- Platform UI assets are served with no ETag, so each revalidation downloads the whole file.
- `platform.connection` has no created and updated stamp columns.
- Business record history retains its existing trigger policy. Diagnostic retention is the shared four-class object policy in decision 8; there is no new SQL connection-log retention scheme.
- `docs/architecture/data-access.md` now carries a date and names the owner's rulings. Repo design docs carry no dates.

**Remaining external/source checks**

- The default Content-Type S3 and GCS give an object stored without one.
- That Cloud KMS has no client-side key cache.
- Whether the platform domain is on the public suffix list. It matters less than first written: session cookies carry no Domain, and the proxy accepts session writes from the same origin only (F, `services/web/src/browser_session.rs::allows_session_write`).
- The earlier clone lacked the `web/wfe` submodule; it is initialized in the December 11 review checkout. Whether the unused workspace dependency should be removed remains the slice 6 tidy-up, not missing-source evidence.

## Evidence index

References retain their pinned revisions as listed in “How this was checked.” Historical source links establish original mechanisms or still-open format work; they do not imply those revisions are the current release. Official dependency documentation establishes behavior, not a successful WAMN deployment. Resolved findings retain only the evidence needed by their register entry. One index replaces the separate amendment appendices.

| Ref | Source and relevance |
| --- | --- |
| [L1] | Standard six-level logging WIT in pinned wasmCloud. |
| [L2] | WAMN component admission; [workload interface construction](https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/crates/env/src/app_chart/plan.rs) and [generated guest worlds](https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/crates/codegen/src/generate/component.rs). |
| [L3] | Native observability, formatting and sampled spans; [invocation authority](https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/crates/plugin/src/scope_registry.rs) supplies trusted context separately. |
| [L4] | Workflow service diagnostics; [host-owned workflow app association](https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/services/host/src/host/workflow.rs). |
| [L5] | Runtime plugin override hooks, pinned Wasmtime [P2 output](https://github.com/bytecodealliance/wasmtime/blob/v48.0.11/crates/wasi/src/p2/stdio.rs) and [P3 output](https://github.com/bytecodealliance/wasmtime/blob/v48.0.11/crates/wasi/src/p3/cli/host.rs), plus [inherited streams](https://github.com/wasmCloud/wasmCloud/blob/d3c15be871f65b82a60cd33ba80aa7d450fa7dc7/crates/wash-runtime/src/engine/linked_call.rs). |
| [L6] | Fluent Bit Tail, offsets, buffers and source-file handling; [pinned chart defaults](https://github.com/fluent/helm-charts/blob/fluent-bit-0.59.0/charts/fluent-bit/values.yaml), [v5.1.5 size parsers](https://github.com/fluent/fluent-bit/blob/v5.1.5/src/flb_utils.c), and [Tail buffer settings](https://github.com/fluent/fluent-bit/blob/v5.1.5/plugins/in_tail/tail.c). |
| [L7] | Native GCS output; [v5.1.5 upload-time/key generation](https://github.com/fluent/fluent-bit/blob/v5.1.5/plugins/out_gcs/gcs.c) and [per-tag storage](https://github.com/fluent/fluent-bit/blob/v5.1.5/plugins/out_gcs/gcs_store.c). |
| [L8] | Native S3 output and Parquet PUT mode; [pinned key formatting](https://github.com/fluent/fluent-bit/blob/v5.1.5/plugins/out_s3/s3.c). |
| [L9] | AWS for Fluent Bit 3.5.13 image source and its upstream version; [build file](https://github.com/aws/aws-for-fluent-bit/blob/v3.5.13/scripts/dockerfiles/build/Dockerfile.compile) and [stock chart version](https://github.com/fluent/helm-charts/blob/fluent-bit-0.59.0/charts/fluent-bit/Chart.yaml). |
| [L10] | Existing WAMN storage clients; [streaming object APIs](https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/crates/storage/src/store.rs), [GKE workload identity](https://docs.cloud.google.com/kubernetes-engine/docs/concepts/workload-identity), and [GCS managed folders](https://docs.cloud.google.com/storage/docs/managed-folders). |
| [L11] | Existing host OTLP settings; [current GCP logs/traces archive](https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/deploy/charts/platform/values-gcp.yaml). |
| [L12] | Kubernetes source logs, rotation, previous-container access and node history. |
| [L13] | GCS lifecycle rules and timing; [S3 lifecycle prefix filters](https://docs.aws.amazon.com/AmazonS3/latest/userguide/intro-lifecycle-filters.html). RustFS parity is a deployment check. |
| [L14] | Arrow JSON inference, including nested values and date-like strings. |
| [L15] | DuckDB JSON-lines reading with stated column types; [Parquet reading](https://duckdb.org/docs/stable/data/parquet/overview) for a later review. |
| [L16] | Existing control authorization; [route authority declarations](https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/crates/routes/src/host_route.rs). |
| [L17] | Existing control scratch/resources; [DuckDB configuration](https://duckdb.org/docs/2.0/configuration/overview) and [allocation limits](https://duckdb.org/docs/2.0/guides/performance/oom). |
| [L18] | JSON escaping; [Fluent Bit multiline limits](https://docs.fluentbit.io/manual/data-pipeline/parsers/multiline-parsing), [v5.1.5 global setting](https://github.com/fluent/fluent-bit/blob/v5.1.5/src/flb_config.c), and [truncation implementation](https://github.com/fluent/fluent-bit/blob/v5.1.5/src/multiline/flb_ml_group.c). The 12 MiB top-level / 14 MiB nested examples are calculated from two escaped 1 MiB strings. |
| [L19] | Host HTTP credential injection; [bound-call context/outcomes](https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/crates/plugin/src/bound_http.rs) and [OAuth's operational-history consumer](https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/crates/connection/src/project_connections/oauth.rs). |
| [L20] | Existing REST workflow's separate consumer and checkpoint nodes; [guest transaction handle](https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/crates/plugin/src/operation_sql/mod.rs). |
| [C1] | Current per-copy release checks and [deploy-worker RBAC](https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/deploy/charts/project/templates/operations.yaml). |
| [C2] | Actual two-pool workflow admission/lease test. |
| [C3] | PostgreSQL logical tuple/message format; [transactional message XID allocation](https://github.com/postgres/postgres/blob/REL_18_0/src/backend/replication/logical/message.c), and [current WAMN write-only causation emission](https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/crates/plugin/src/operation_transaction.rs). |
| [C4] | AWS documents S3 region/signature mismatch as a bad-request cause. This establishes the compatibility concern; no WAMN live request was executed. |
| [R1] | Kubelet's periodic size check and log rotation, pinned to the [actual kind node version](https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/deploy/kind/kind-config.yaml). |
| [R2] | DuckDB CLI noninteractive/in-memory operation; [exact CLI arguments](https://duckdb.org/docs/2.0/clients/cli/arguments) and [explicitly typed JSON input](https://duckdb.org/docs/2.0/data/json/loading_json). |
| [R3] | Linux address-space resource limit; distinguish virtual address space from RSS and container-wide isolation. |
| [R4] | OAuth Security BCP: redirect-flow and CSRF protections, including conditions on relying on PKCE. |
| [R5] | WAMN browser-session forwarding, Strict host-only cookies, and unconditional upstream `Set-Cookie` removal in `respond`. |
| [R7] | Cookie paths are not browser security isolation; application paths share their origin. |
| [R8] | Existing project principal types and seeds; [connection deactivation](https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/services/control/src/connections/project/administration.rs). |
| [R9] | Artifact Registry cleanup and immutable-tag exclusions; [ambiguous repository documentation](https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/docs/operations/gcp.md). |
| [R10] | DuckDB's supported jemalloc platforms and environment configuration; [v2.0.1 CPU detection and allocator defaults](https://github.com/duckdb/duckdb/blob/v2.0.1/third_party/jemalloc/src/jemalloc.c). The tuning suggestion has not been measured in WAMN. |
| [R11] | DuckDB extension/file-access settings and configuration locking; [v2.0.1 linked JSON/Parquet configuration](https://github.com/duckdb/duckdb/blob/v2.0.1/extension/extension_config.cmake), [allowlist normalization](https://github.com/duckdb/duckdb/blob/v2.0.1/src/main/config.cpp), and [relative-path resolution](https://github.com/duckdb/duckdb/blob/v2.0.1/src/common/local_file_system.cpp). Qualification checks the packaged binary, not merely the source build defaults. |
| [R13] | Kubernetes Deployment strategy defaults, percentage rounding and minimum readiness delay. Effective cluster settings and application availability remain unverified. |
| [Q1] | External platform/infrastructure values and generated overrides; [install orchestration](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/crates/platform-install/src/install.rs), [CLI deployment input](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/services/cli/src/platform_verbs.rs), and [GCP deployment instructions](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/docs/operations/deployment.md). |
| [Q2] | Typed env/project configuration; [no-build apply request](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/services/cli/src/env_requests.rs), [derived PostgreSQL budgets](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/crates/env/src/platform_env.rs), [role limits](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/crates/env/src/roles.rs), and [literal project parameters](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/deploy/charts/project/templates/cluster.yaml). |
| [Q4] | Generated org/control values; [control template](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/deploy/charts/org/templates/control.yaml), [host values owner](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/crates/env/src/env/ensure.rs), [host chart rendering](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/deploy/charts/env/templates/host.yaml), and [host arguments/settings](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/services/host/src/host.rs). |
| [Q5] | Bundle-digest-only skip and existing sequential, first-error rollout; [environment provisioning](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/crates/platform-install/src/env_install.rs), [copied worker settings](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/deploy/charts/env-boundary/templates/worker-settings.yaml), and [environment lifecycle locking](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/crates/env/src/registry/lifecycle_lock.rs). |
| [Q6] | Build/stamp-only flow and deployment-dependent UI artifact selection; [chart payload assembly](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/crates/platform-install/src/release_chart/bundle.rs). |
| [Q7] | Shared NATS/web/identity values; [identity settings](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/deploy/charts/platform/templates/identity-settings.yaml), [identity deployment](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/deploy/charts/platform/templates/identity-deployment.yaml), [web settings reader](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/services/web/src/lib.rs), [CDC deployment](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/deploy/charts/project/templates/cdc-reader.yaml), and [device-edge TOML reader](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/services/edge/src/config.rs). |
| [Q8] | Project refresh persistence/application ordering; [shared env lifecycle](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/crates/env/src/env/lifecycle.rs) and [stored configuration](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/crates/env/src/registry/configuration.rs). |
| [Q9] | Helm values/schema application; [Kubernetes configuration update behavior](https://kubernetes.io/docs/tutorials/configuration/updating-configuration-via-a-configmap/). These explain available mechanisms, not a WAMN live test. |
| [Q10] | Platform UI runtime config; [relative API transport](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/apps/platform_ui/src/shell.tsx), [web response-time config/base path](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/services/web/src/lib.rs), [inventory client](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/apps/wamn_inventory/web/src/main.tsx), [issue-tracker client](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/apps/wamn_issue_tracker/web/src/main.tsx), [authored web build](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/crates/build/src/lib.rs), and [Vite build-time environment substitution](https://vite.dev/guide/env-and-mode). This is a scoped source check, not inspection of built assets. |
| [Q11] | Helm precedence/reuse flags and [Helm 4.3.2 coalescing](https://github.com/helm/helm/blob/v4.3.2/pkg/chart/common/util/coalesce.go); [WAMN ordered values handoff](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/crates/kubernetes/src/helm.rs). One supplied file still coalesces with packaged chart defaults. |
| [Q12] | CloudNativePG 1.30.2 parameter ownership; [primary/replica update ordering](https://github.com/cloudnative-pg/cloudnative-pg/blob/v1.30.2/docs/src/controller.md). WAMN vendors [chart 0.29.2](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/deploy/charts/infrastructure/Chart.yaml), whose packaged metadata declares application version 1.30.2. |
| [Q13] | Existing effective connection-limit wait; [scale-up application ordering](https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/crates/env/src/env/refresh.rs), [PostgreSQL 18 setting contexts](https://www.postgresql.org/docs/18/view-pg-settings.html), and [exact GUC definitions](https://github.com/postgres/postgres/blob/REL_18_0/src/backend/utils/misc/guc_tables.c). |
| [D6] | `env/operation.rs::apply_sql` per-package capture calls; [capture/project release implementation](https://github.com/dkkloimwieder/wamn/blob/26ed2df95808dcc53140d1fe143427d7fb3ac495/crates/env/src/env/release.rs), [full project chart values](https://github.com/dkkloimwieder/wamn/blob/26ed2df95808dcc53140d1fe143427d7fb3ac495/crates/env/src/env/chart_values.rs), and [capture pause/resume](https://github.com/dkkloimwieder/wamn/blob/26ed2df95808dcc53140d1fe143427d7fb3ac495/crates/env/src/env/capture_gap.rs). Establishes slot removal, Publication resource reconciliation and full chart reuse; it does not establish observed event loss. |
| [D11] | WAMN's checked Publication reclaim policy; [publication chart](https://github.com/dkkloimwieder/wamn/blob/26ed2df95808dcc53140d1fe143427d7fb3ac495/deploy/charts/project/templates/publication.yaml); CNPG 1.30.2 [delete/reconcile controller](https://github.com/cloudnative-pg/cloudnative-pg/blob/v1.30.2/internal/management/controller/publication_controller.go), [create/alter SQL](https://github.com/cloudnative-pg/cloudnative-pg/blob/v1.30.2/internal/management/controller/publication_controller_sql.go), and [Publication API mutability](https://github.com/cloudnative-pg/cloudnative-pg/blob/v1.30.2/api/v1/publication_types.go). [PostgreSQL 18.0 `LoadPublications`](https://github.com/postgres/postgres/blob/REL_18_0/src/backend/replication/pgoutput/pgoutput.c) warns/skips missing publications. These sources refute the proposed permanent-wedge finding for the retained-publication path; they do not qualify live capture continuity. |
| [D15] | `reader.rs::trim_message` still uses the `unavailable` list and per-image sorting; [replication key lookup](https://github.com/dkkloimwieder/wamn/blob/26ed2df95808dcc53140d1fe143427d7fb3ac495/services/cdc-reader/src/replication.rs), [current event format](https://github.com/dkkloimwieder/wamn/blob/26ed2df95808dcc53140d1fe143427d7fb3ac495/crates/event/src/lib.rs), [history actor lookup](https://github.com/dkkloimwieder/wamn/blob/26ed2df95808dcc53140d1fe143427d7fb3ac495/crates/plugin/src/run_store.rs), and [write-transaction causation](https://github.com/dkkloimwieder/wamn/blob/26ed2df95808dcc53140d1fe143427d7fb3ac495/crates/plugin/src/operation_transaction.rs). The 13-byte planned placeholder cost is a JSON serialization calculation, not a measured current-format size guarantee. |
| [D16] | PostgreSQL 18.0 [historic decoding snapshots](https://github.com/postgres/postgres/blob/REL_18_0/src/backend/replication/logical/reorderbuffer.c), [Relation flags and update tuple encoding](https://github.com/postgres/postgres/blob/REL_18_0/src/backend/replication/logical/proto.c), and [external identity extraction](https://github.com/postgres/postgres/blob/REL_18_0/src/backend/access/heap/heapam.c). `ExtractReplicaIdentity` is requested for changed or externally stored identity attributes and flattens the latter. Distinguishes the proposed historical-PK requirement from the incorrect claim that unchanged external keys necessarily lack an old key tuple. |
| [D17] | WAMN's current event/causation decoding; [publication action constant and unexpected TRUNCATE handling](https://github.com/dkkloimwieder/wamn/blob/26ed2df95808dcc53140d1fe143427d7fb3ac495/crates/event/src/reader.rs), [Publication template](https://github.com/dkkloimwieder/wamn/blob/26ed2df95808dcc53140d1fe143427d7fb3ac495/deploy/charts/project/templates/publication.yaml), and [generated-column catalog support](https://github.com/dkkloimwieder/wamn/blob/26ed2df95808dcc53140d1fe143427d7fb3ac495/crates/codegen/src/catalog.rs). [PostgreSQL 18 publication parameters](https://www.postgresql.org/docs/18/sql-createpublication.html) establish default generated-column omission and identity-column requirements. Current strict decoders create a future cutover dependency, not an observed mixed-format incident. |
| [D18] | App deploy/apply ordering and explicit capture selection; [owning-model selection and all-model metadata](https://github.com/dkkloimwieder/wamn/blob/26ed2df95808dcc53140d1fe143427d7fb3ac495/crates/package/src/package_schema.rs), [migration commit and metadata setup](https://github.com/dkkloimwieder/wamn/blob/26ed2df95808dcc53140d1fe143427d7fb3ac495/crates/env/src/apply_package.rs), [entity maps](https://github.com/dkkloimwieder/wamn/blob/26ed2df95808dcc53140d1fe143427d7fb3ac495/crates/env/src/apply_package/entity_maps.rs), and [slot inactivity/drop checks](https://github.com/dkkloimwieder/wamn/blob/26ed2df95808dcc53140d1fe143427d7fb3ac495/crates/env/src/env_sql_effects.rs). [PostgreSQL 18.0 publication membership lookup](https://github.com/postgres/postgres/blob/REL_18_0/src/backend/replication/pgoutput/pgoutput.c) and [schema publication semantics](https://www.postgresql.org/docs/18/sql-createpublication.html) support the options comparison; they do not demonstrate WAMN event loss. |
| [D19] | Durable run causation checks, root index and lineage trigger; [run admission and recovered-lease decoding](https://github.com/dkkloimwieder/wamn/blob/26ed2df95808dcc53140d1fe143427d7fb3ac495/crates/plugin/src/run_store.rs), [lease selection](https://github.com/dkkloimwieder/wamn/blob/26ed2df95808dcc53140d1fe143427d7fb3ac495/crates/plugin/src/run_store/queue.rs), [workload admission](https://github.com/dkkloimwieder/wamn/blob/26ed2df95808dcc53140d1fe143427d7fb3ac495/services/host/src/host/workflow/admission.rs), and [event depth guard](https://github.com/dkkloimwieder/wamn/blob/26ed2df95808dcc53140d1fe143427d7fb3ac495/crates/event/src/matching.rs). Together with [D15]'s transaction causation, identifies the consumers to change together when adopting scalar depth. |
| [U1] | Current per-message reader and acknowledgement/commit accounting; [broker publisher](https://github.com/dkkloimwieder/wamn/blob/fa67f13c1706eadbeb819b1e0f601be0316e0cdb/crates/broker/src/publisher.rs), [stream declaration/matcher](https://github.com/dkkloimwieder/wamn/blob/fa67f13c1706eadbeb819b1e0f601be0316e0cdb/crates/broker/src/events.rs), [both provisioning paths](https://github.com/dkkloimwieder/wamn/blob/fa67f13c1706eadbeb819b1e0f601be0316e0cdb/crates/broker/src/deployment.rs), and [768-event restart test](https://github.com/dkkloimwieder/wamn/blob/fa67f13c1706eadbeb819b1e0f601be0316e0cdb/crates/identity/tests/nats_isolation/cdc_writer.rs). Deletion was checked against the original D baseline and the Part 4 commits. |
| [U2] | Current CDC process retries/readiness; [probe implementation and integrated tests](https://github.com/dkkloimwieder/wamn/blob/fa67f13c1706eadbeb819b1e0f601be0316e0cdb/services/cdc-reader/src/readiness.rs), [replication, feedback, timeline and confirmation-age monitor](https://github.com/dkkloimwieder/wamn/blob/fa67f13c1706eadbeb819b1e0f601be0316e0cdb/services/cdc-reader/src/replication.rs), [source-gap recovery](https://github.com/dkkloimwieder/wamn/blob/fa67f13c1706eadbeb819b1e0f601be0316e0cdb/crates/env/src/env/capture_gap/recovery.rs), and [slot inspection/repair](https://github.com/dkkloimwieder/wamn/blob/fa67f13c1706eadbeb819b1e0f601be0316e0cdb/crates/env/src/env_sql_effects.rs). |
| [U3] | Single-pass lifecycle selection; [project refresh/application](https://github.com/dkkloimwieder/wamn/blob/fa67f13c1706eadbeb819b1e0f601be0316e0cdb/crates/env/src/env/refresh.rs), [pending/success persistence](https://github.com/dkkloimwieder/wamn/blob/fa67f13c1706eadbeb819b1e0f601be0316e0cdb/crates/env/src/registry/configuration.rs), and [rollout journey](https://github.com/dkkloimwieder/wamn/blob/fa67f13c1706eadbeb819b1e0f601be0316e0cdb/tests/journey-tests/tests/rollout.rs). Resolves DEP-01's duplicate pass while leaving the separate decrease-ordering and capture-lifecycle limits explicit. |
| [U7] | Official chart [0.29.2 metadata](https://github.com/cloudnative-pg/charts/blob/cloudnative-pg-v0.29.2/charts/cloudnative-pg/Chart.yaml) declares 1.30.2; [0.30.0 metadata](https://github.com/cloudnative-pg/charts/blob/cloudnative-pg-v0.30.0/charts/cloudnative-pg/Chart.yaml) declares 1.31.0. The [0.29.2 image override](https://github.com/cloudnative-pg/charts/blob/cloudnative-pg-v0.29.2/charts/cloudnative-pg/templates/deployment.yaml) supports the selected 1.30.3 image; current selection is [E1]. |
| [T1] | Current reader cause reporting; [sampler failure/staleness/recovery reporting and lost-position policy](https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/crates/plugin/src/capture.rs), [safe row/processing errors](https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/crates/event/src/reader.rs), and [corrected workflow-input documentation](https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/docs/architecture/execution.md). Fixes are tied to the PA-01/PA-02 commits in section 27.1. |
| [T3] | Current WAL parameter resolver; [throttle headroom formula and independent sampler](https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/crates/plugin/src/capture.rs). PostgreSQL 19 [slot view](https://www.postgresql.org/docs/19/view-pg-replication-slots.html) and [safe-WAL calculation at `19674c7e`](https://github.com/postgres/postgres/blob/19674c7e22d406d2413aca236ad2538c33d67119/src/backend/replication/slotfuncs.c) establish `reserved`/`extended` semantics and retention interaction. |
| [T4] | Package migrations and post-migration map commit; [per-package capture update](https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/crates/env/src/env/operation.rs), [position creation and CDC map grants](https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/crates/env/src/capture_sql.rs), [ordinary schema grants](https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/crates/env/src/project_migration.rs), and [documented partial migration commits](https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/docs/operations/deployment.md). |
| [T5] | Positive relation-classification cache, filtering and acknowledgement/confirmation owner; [all-model map reconciliation](https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/crates/env/src/apply_package/entity_maps.rs), [capture-owner selection](https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/crates/package/src/package_schema.rs), and [manifest ownership rule](https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/crates/package/src/manifest.rs). |
| [T6] | Official PostgreSQL 19 CREATE PUBLICATION, [ALTER PUBLICATION](https://www.postgresql.org/docs/19/sql-alterpublication.html), [transactional membership and replica identity](https://www.postgresql.org/docs/19/logical-replication-publication.html), [logical decoding/position concepts](https://www.postgresql.org/docs/19/logicaldecoding-explanation.html), and [PG19 pgoutput exclusion/historic-cache implementation](https://github.com/postgres/postgres/blob/19674c7e22d406d2413aca236ad2538c33d67119/src/backend/replication/pgoutput/pgoutput.c). These distinguish server suppression from reader classification. |
| [T7] | CNPG `v1.30.3` Publication API supports allTables but no EXCEPT field; [create/alter implementation](https://github.com/cloudnative-pg/cloudnative-pg/blob/v1.30.3/internal/management/controller/publication_controller_sql.go) does not normally clear externally added exclusions on its all-tables alter path. Official [1.31.0/1.30.3 release and security scope](https://cloudnative-pg.io/releases/cloudnative-pg-1-31.0-released/) confirms PG19 support and the password-verifier fix; it does not establish WAMN log exposure. |
| [T8] | Existing lifecycle event observation and confirmation checks; [reader retained-WAL measurement](https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/services/cdc-reader/src/replication.rs), [sampler paused-clock tests](https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/crates/plugin/src/capture.rs), and [test/acceptance instructions](https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/docs/operations/running-tests.md). No tests were executed by this review. |
| [E1] | Acceptance head/image preparation; [image pin](https://github.com/dkkloimwieder/wamn/blob/feacb641d2030c9ce7ad9809f017cf591f19dd88/deploy/charts/infrastructure/postgres-image), [operator selection](https://github.com/dkkloimwieder/wamn/blob/feacb641d2030c9ce7ad9809f017cf591f19dd88/deploy/charts/infrastructure/values.yaml), [codegen version owner](https://github.com/dkkloimwieder/wamn/blob/feacb641d2030c9ce7ad9809f017cf591f19dd88/crates/codegen/src/describe_cache.rs) and [PG19 preparation/check report](https://github.com/dkkloimwieder/wamn/commit/3367cacd3bc1edf57ef9076288176ef95423c731). Git ancestry confirms current main is included; no deployed acceptance report was found in the inspected change set. |
| [E2] | Current DB capacity/WAL derivation; [configuration input](https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/crates/env/src/env/document/file.rs), [project parameters](https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/deploy/charts/project/templates/cluster.yaml), [digest-only rollout](https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/crates/platform-install/src/rollout.rs), [project apply/retry](https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/crates/env/src/env/refresh.rs) and [shared host success boundary](https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/crates/env/src/env/lifecycle.rs). These establish the narrow initial configuration defects and existing retry mechanics. |
| [E3] | Current rollout journey: single-pass selection, shared-capacity changes and partial-failure retry. [Inventory application-upgrade journey](https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/tests/journey-tests/tests/inventory.rs) is a distinct application-package transition. Inspection establishes assertions, not execution or a previous-platform-release qualification. |
| [E4] | Source-stream Limits/DiscardOld/age/byte configuration; [durable consumer](https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/services/host/src/host/workflow/broker.rs), [admit-before-ack consumer](https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/apps/guests/workflow-service/src/service.rs), [existing retention-qualified delivery wording](https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/docs/architecture/platform-services.md). Official NATS [limits/discard behavior](https://docs.nats.io/learn/jetstream/shaping-the-stream) and [retention policies](https://docs.nats.io/learn/jetstream/retention-policies) establish that consumer acknowledgements do not extend Limits retention. |
| [E5] | Run 14 report on the benchmark branch: historical tuning, upgrade failures and explicit performance/evidence limits. Its original temporary operation/readback files were unavailable; the report is not a current-main reproduction or a proven tuning optimum. |
| [E6] | PostgreSQL19 resource settings and memory considerations; [connection settings](https://www.postgresql.org/docs/19/runtime-config-connection.html) establish that max_connections is startup-only. Dependency behavior, not WAMN runtime acceptance. |

[L1]: https://github.com/wasmCloud/wasmCloud/blob/d3c15be871f65b82a60cd33ba80aa7d450fa7dc7/crates/wash-runtime/wit/deps/wasi-logging-0.1.0-draft/package.wit
[L2]: https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/crates/component-policy/src/lib.rs
[L3]: https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/crates/observability/src/lib.rs
[L4]: https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/apps/guests/workflow-service/src/service.rs
[L5]: https://github.com/wasmCloud/wasmCloud/blob/d3c15be871f65b82a60cd33ba80aa7d450fa7dc7/crates/wash-runtime/src/plugin/mod.rs
[L6]: https://docs.fluentbit.io/manual/data-pipeline/inputs/tail
[L7]: https://docs.fluentbit.io/manual/data-pipeline/outputs/gcs
[L8]: https://docs.fluentbit.io/manual/data-pipeline/outputs/s3
[L9]: https://github.com/aws/aws-for-fluent-bit/blob/v3.5.13/linux.version
[L10]: https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/crates/storage/src/client.rs
[L11]: https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/deploy/charts/env/templates/host.yaml
[L12]: https://kubernetes.io/docs/concepts/cluster-administration/logging/
[L13]: https://docs.cloud.google.com/storage/docs/lifecycle
[L14]: https://arrow.apache.org/docs/cpp/json.html
[L15]: https://duckdb.org/docs/stable/data/json/loading_json
[L16]: https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/services/control/src/control_route.rs
[L17]: https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/deploy/charts/org/templates/control.yaml
[L18]: https://www.rfc-editor.org/rfc/rfc8259#section-7
[L19]: https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/crates/http/src/authentication.rs
[L20]: https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/apps/rest_connector/tests/workflows/rest_item.json
[C1]: https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/crates/kubernetes/src/deployment_components.rs
[C2]: https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/services/host/src/host/workflow/admission.rs
[C3]: https://www.postgresql.org/docs/18/protocol-logicalrep-message-formats.html
[C4]: https://docs.aws.amazon.com/AmazonCloudFront/latest/DeveloperGuide/http-400-bad-request.html
[R1]: https://github.com/kubernetes/kubernetes/blob/v1.37.0/pkg/kubelet/logs/container_log_manager.go
[R2]: https://duckdb.org/docs/2.0/clients/cli/overview
[R3]: https://man7.org/linux/man-pages/man2/getrlimit.2.html
[R4]: https://www.rfc-editor.org/rfc/rfc9700.html
[R5]: https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/services/web/src/browser_session.rs
[R7]: https://www.rfc-editor.org/rfc/rfc6265.html#section-4.1.2.4
[R8]: https://github.com/dkkloimwieder/wamn/blob/7a44f4e2f937d10526b5b712bf4fa00b2ece5aee/deploy/sql/project/0001_initial.sql
[R9]: https://docs.cloud.google.com/artifact-registry/docs/repositories/cleanup-policy
[R10]: https://duckdb.org/docs/2.0/internals/jemalloc
[R11]: https://duckdb.org/docs/2.0/operations_manual/securing_duckdb/overview
[R13]: https://kubernetes.io/docs/concepts/workloads/controllers/deployment/
[Q1]: https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/crates/platform-install/src/platform_install.rs
[Q2]: https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/crates/env/src/env/document/file.rs
[Q4]: https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/crates/platform-install/src/org.rs
[Q5]: https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/crates/platform-install/src/rollout.rs
[Q6]: https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/xtask/src/platform.rs
[Q7]: https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/deploy/charts/platform/values.yaml
[Q8]: https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/crates/env/src/env/refresh.rs
[Q9]: https://helm.sh/docs/topics/charts/
[Q10]: https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/apps/platform_ui/src/config.ts
[Q11]: https://helm.sh/docs/helm/helm_upgrade/
[Q12]: https://github.com/cloudnative-pg/cloudnative-pg/blob/v1.30.2/docs/src/postgresql_conf.md
[Q13]: https://github.com/dkkloimwieder/wamn/blob/af783989372519ce75138da03ea74050ec2f1575/crates/env/src/env/release.rs
[D6]: https://github.com/dkkloimwieder/wamn/blob/26ed2df95808dcc53140d1fe143427d7fb3ac495/crates/env/src/env/operation.rs
[D11]: https://github.com/dkkloimwieder/wamn/blob/26ed2df95808dcc53140d1fe143427d7fb3ac495/crates/kubernetes/src/deployment_components.rs
[D15]: https://github.com/dkkloimwieder/wamn/blob/26ed2df95808dcc53140d1fe143427d7fb3ac495/crates/event/src/reader.rs
[D16]: https://github.com/postgres/postgres/blob/REL_18_0/src/backend/access/heap/heapam.c
[D17]: https://github.com/dkkloimwieder/wamn/blob/26ed2df95808dcc53140d1fe143427d7fb3ac495/crates/event/src/lib.rs
[D18]: https://github.com/dkkloimwieder/wamn/blob/26ed2df95808dcc53140d1fe143427d7fb3ac495/crates/env/src/env/operation.rs
[D19]: https://github.com/dkkloimwieder/wamn/blob/26ed2df95808dcc53140d1fe143427d7fb3ac495/deploy/sql/project/0001_initial.sql
[U1]: https://github.com/dkkloimwieder/wamn/blob/fa67f13c1706eadbeb819b1e0f601be0316e0cdb/crates/event/src/reader.rs
[U2]: https://github.com/dkkloimwieder/wamn/blob/fa67f13c1706eadbeb819b1e0f601be0316e0cdb/services/cdc-reader/src/lib.rs
[U3]: https://github.com/dkkloimwieder/wamn/blob/fa67f13c1706eadbeb819b1e0f601be0316e0cdb/crates/env/src/env/lifecycle.rs
[U7]: https://github.com/cloudnative-pg/charts/blob/cloudnative-pg-v0.29.2/charts/cloudnative-pg/Chart.yaml
[T1]: https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/services/cdc-reader/src/lib.rs
[T3]: https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/crates/env/src/platform_env.rs
[T4]: https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/crates/env/src/apply_package.rs
[T5]: https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/crates/event/src/reader.rs
[T6]: https://www.postgresql.org/docs/19/sql-createpublication.html
[T7]: https://github.com/cloudnative-pg/cloudnative-pg/blob/v1.30.3/api/v1/publication_types.go
[T8]: https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/tests/journey-tests/tests/lifecycle.rs
[E1]: https://github.com/dkkloimwieder/wamn/commit/feacb641d2030c9ce7ad9809f017cf591f19dd88
[E2]: https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/crates/env/src/platform_env.rs
[E3]: https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/tests/journey-tests/tests/rollout.rs
[E4]: https://github.com/dkkloimwieder/wamn/blob/4a791065669149ced1affb74073c914de40e82da/crates/broker/src/events.rs
[E5]: https://github.com/dkkloimwieder/wamn/blob/b077876024e1bc52c001ac56a5009d28fbcf7bf4/docs/operations/inventory-bench-report-2026-12-11-run14.md
[E6]: https://www.postgresql.org/docs/19/runtime-config-resource.html
