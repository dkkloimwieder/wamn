# WAMN — Issue Tracker MVP

**Status:** DRAFT v0.9 · 2026-12-05
**Purpose:** Scope, specify, plan and track implementation of WAMN applications and work within a WAMN project.
**Platform baseline:** wamn `main` at `1ecbad6b`, read 2026-12-05. Not built or run.

## 1. Product model

An **issue** is the primary work record. Each independently scoped, assigned, discussed or completed piece of work is an issue. Planning organizes issues into a hierarchy, connects prerequisites, orders the backlog and selects delivery targets. Specifications live on the issues they describe or in linked documents.

The tracker answers:

- What are we building, and what is in this delivery?
- What behavior and acceptance criteria are agreed?
- How is the work broken down, and who owns each part?
- What is ready to start, what is blocked, and why?
- What is in progress or in review?
- What is accepted, and what remains?

There is no tracker-owned project, application, scope container or master document. **Project** means a WAMN project. **App** means a WAMN application. Epics, milestones, features, tasks and bugs are issue types. A standalone task or bug needs no parent and no document.

### 1.1 Placement

- The tracker is one WAMN application, installed in the org's project whose work it tracks. That org and project are implicit; there is no customer or project record.
- `issue.app` optionally names the WAMN application the issue concerns. NULL means project-wide work or no target chosen yet. Relationships may cross applications in the project. Cross-project relationships are out of scope.
- `issue.app` holds an AppName (1–40 bytes, lowercase letters, digits, single hyphens, starts and ends with a letter or digit; `docs/architecture/naming.md`). A name is valid before its first deployment. The tracker keeps no deployment registry.
- The authoritative tracker runs in an environment whose file does not set `disposable: true`, so `wamn schema reset` cannot discard its data. Applications in a project share its database, backup and reset lifecycle.

## 2. Work, specifications and delivery targets

### 2.1 Issue

| Field | Column | Meaning |
|---|---|---|
| ID, number | `id`, `number` | uuid identity; readable number such as `ISS000123` |
| Title | `title` | The outcome, change or problem |
| Type | `type_id` | `epic`, `milestone`, `feature`, `task`, `bug` |
| Description | `description` | Context, scope, behavior, design detail (Markdown) |
| Acceptance criteria | `acceptance_criteria` | What establishes the work is complete (Markdown) |
| Status | `status_id` | Lifecycle stage (§3.2) |
| Priority | `priority_id` | `urgent`, `high`, `normal`, `low` |
| Position | `issue_position.position` | Shared backlog order, server-owned, in its own table (§3.3) |
| Assignee | `assignee_id` | Optional `platform."user"` |
| Parent | `parent_id` | Optional containing issue |
| App | `app` | Optional WAMN application name |
| Dates | `scheduled_start_at`, `scheduled_end_at`, `actual_start_at`, `actual_end_at` | Optional event dates (§2.4 rule), set by the user; no status sets them |
| Revision, stamps | `row_version`, `created_*`, `updated_*` | Concurrent-edit protection, record history |

A typical decomposition is epic → feature → tasks; levels are optional. An investigation is a task whose acceptance outcome is an answer or a recorded decision. Types are labels on one model, not separate object systems or a required type hierarchy.

### 2.2 Hierarchy

- `issue.parent_id` puts an issue in another issue's scope. One parent per issue, any depth up to 16 levels, no self-parent, no cycles.
- Users create, attach, detach and reparent issues. Parentage copies nothing: status, assignee and app are stored choices. The UI may prefill a new child's values.
- Detail shows the ancestor path, the immediate children (paged) and direct-child counts by status. Completed and cancelled children are counted apart.
- Parent status is explicit. Completing, cancelling or reopening a parent changes no child. A closed parent with open children shows the discrepancy, and the children stay in the normal work views.

### 2.3 Specifications and documents

- Ordinary work is specified on its issue. A feature's description can hold its full behavioral specification.
- A **document** holds shared or substantial material: title, Markdown body, archived flag, revision and stamps. `issue_document` links documents to issues, many to many.
- Document detail lists the issues that link it. Issue detail lists its documents. Either can exist without the other. No master document, no document workflow.
- Acceptance criteria stay concrete on the issue even when behavior lives in a document. Discussion and evidence go in comments.
- A document edit reopens no issue. Platform record history is the edit history. Approvals, baselines, live collaborative editing and a separate document-version system are out of scope.
- An archived document keeps its links and is hidden from the default document list.

### 2.4 Milestones and dates

- A milestone is an issue of type `milestone`: a named delivery checkpoint (for example **Inventory MVP**) whose `description` holds its objective and whose `acceptance_criteria` hold its exit criteria, so the content check applies as to any issue. It has statuses, comments, files, documents and dates like any issue; cancelling retires it.
- A milestone stands alone or has blockers. Its blockers are the work it waits for, through the ordinary dependency table (§3.1). An issue can block several milestones. Nothing cascades: blockers do not pass to children, and closing a milestone changes no issue.
- Progress is its blockers: `issue.list` with `blocks` lists them, and `issue.blocker_summary` counts them by type and status. No combined percentage.
- When every blocker is done, a milestone in `ready` with no children appears in Ready to start; that is the signal to close it.
- **Event dates.** Every event-type record has a scheduled date and an actual date; a record with a start and an end has two of each. An issue carries `scheduled_start_at`, `scheduled_end_at`, `actual_start_at`, `actual_end_at`, all optional and set by the user. A milestone uses the end pair: `scheduled_end_at` is its target and `actual_end_at` when it was reached.
- A date is a `timestamptz` instant; the database stores UTC. The UI picks a date and time in the viewer's time zone and shows every date in the viewer's time zone with the zone named (for example `15 Dec 2026 09:00 EST`), because users work across time zones. The viewer's zone comes from the browser; zone settings come later.

## 3. Sequencing, status and progress

### 3.1 Dependencies

- `issue_dependency` stores **blocker → blocked**. It is separate from the parent link and may connect any two issues in the project.
- Refuse a self-link, a duplicate pair and a cycle.
- A dependency is satisfied when the blocker's status has `completed = true`. A cancelled blocker does not satisfy it: cancel the blocked issue or remove the dependency. Reopening a blocker makes the dependency unsatisfied on the next read.
- **Blocked** is derived on read from dependency rows and statuses. There is no stored blocked flag and no background job.
- Dependencies drive views and warnings, not transitions. A user may start or close work with an unsatisfied dependency; it stays visible. A blocker change never changes the blocked issue's status.

### 3.2 Lifecycle

Six seeded statuses. A new issue starts in `backlog` with priority `normal`.

| Code | Meaning | `content_required` | `closed` | `completed` |
|---|---|---|---|---|
| `backlog` | Captured; needs refinement or selection | false | false | false |
| `ready` | Specified enough for the intended work | true | false | false |
| `in_progress` | Work is underway | true | false | false |
| `review` | Ready to verify against acceptance criteria | true | false | false |
| `done` | Accepted as complete | true | true | true |
| `cancelled` | Will not be pursued | false | true | false |

- The status row owns its attributes and its `sort_order`, which orders selects and board columns. `completed` implies `closed` (database check).
- Commands use `content_required`; dependency reads use `completed`; active-work views use `closed`. Codes identify the initial status and view presets. Lookup ids are generated and carry no meaning.
- An issue in a `content_required` status has a nonblank description and nonblank acceptance criteria. Entering such a status, and editing an issue in one, both check this. It checks presence, not adequacy.
- Cancelling and reopening are ordinary status changes. Content edits keep the status. No transition matrix, no automatic parent or child status change, no approvals.

### 3.3 Shared order and ready to start

- Priority is importance. Position is intended sequence. Both are kept.
- `issue_position` holds the order: one row per issue, `id` = the issue's id, `position int8 NOT NULL`. It has no stamps, no log and no revision, so a reorder never touches the `issue` row, its `updated_*`, its history or its `row_version`.
- Positions are dense ranks 1..N, server-owned. Clients send move-before or move-after intent, never a number.
  - A new issue gets N + 1 (the end). `issue.open` inserts the issue and its position in one statement (a data-modifying CTE), as `apps/wamn_inventory/command/inventory/open/add_line.sql` writes two tables.
  - A move places the issue directly before `before_id` or directly after `after_id`. Its new rank, in the order without the moved issue, is the target's rank for `before_id` and the target's rank + 1 for `after_id`; the ranks between the old and new place shift by one, in one `UPDATE`.
  - A move to the place the issue already holds changes no row and refuses nothing.
  - `before_id` or `after_id` equal to `id` refuses `invalid_input`; a missing target refuses `not_found`.
- `position` has no unique key, so the shift stays one statement (a non-deferrable unique key is checked row by row; the catalog reader refuses deferrable keys). `(position, id)` is a total order.
- A filtered view uses the same shared order. There is no private backlog.
- **Ready to start:** status `ready`, no children, every dependency satisfied. Ordered by `(position, id)`; a priority order is offered separately. Parent issues stay in planning and detail views, not in this queue.
- A completed prerequisite changes ready and blocked results on the next read. No scheduler, no propagation, no automatic assignment.

## 4. Schema

Schema `tracker`, package `wamn_issue_tracker`, directory `apps/wamn_issue_tracker`. Ten tables.

- Names follow `<table>_<columns in table order>_<pkey|key|fkey|check|idx>` (`crates/codegen/src/catalog.rs::validate_authored_name`). A column set takes one check, so a nonblank column carries only its `min_lengths` check.
- uuid keys default to `uuidv7()`. Lookup keys are `int4` identity.
- Each lookup has a `sort_order` column: `int4 NOT NULL UNIQUE`, lower first.
- Stamp columns have no default; the platform stamp trigger fills them. Each actor column references `platform."user" (id) ON DELETE RESTRICT`.
- No `ON DELETE CASCADE`. Issues are cancelled, never deleted. Documents are archived. Only relation rows are deleted.

```sql
CREATE TABLE tracker.issue_type (
    id int4 GENERATED BY DEFAULT AS IDENTITY CONSTRAINT issue_type_id_pkey PRIMARY KEY,
    code text NOT NULL CONSTRAINT issue_type_code_key UNIQUE,
    name text NOT NULL,
    sort_order int4 NOT NULL CONSTRAINT issue_type_sort_order_key UNIQUE
);
CREATE INDEX issue_type_id_sort_order_idx ON tracker.issue_type (sort_order, id);

CREATE TABLE tracker.issue_status (
    id int4 GENERATED BY DEFAULT AS IDENTITY CONSTRAINT issue_status_id_pkey PRIMARY KEY,
    code text NOT NULL CONSTRAINT issue_status_code_key UNIQUE,
    name text NOT NULL,
    sort_order int4 NOT NULL CONSTRAINT issue_status_sort_order_key UNIQUE,
    content_required boolean NOT NULL,
    closed boolean NOT NULL,
    completed boolean NOT NULL,
    CONSTRAINT issue_status_closed_completed_check CHECK (closed OR NOT completed)
);
CREATE INDEX issue_status_id_sort_order_idx ON tracker.issue_status (sort_order, id);

CREATE TABLE tracker.issue_priority (
    id int4 GENERATED BY DEFAULT AS IDENTITY CONSTRAINT issue_priority_id_pkey PRIMARY KEY,
    code text NOT NULL CONSTRAINT issue_priority_code_key UNIQUE,
    name text NOT NULL,
    sort_order int4 NOT NULL CONSTRAINT issue_priority_sort_order_key UNIQUE
);
CREATE INDEX issue_priority_id_sort_order_idx ON tracker.issue_priority (sort_order, id);

CREATE TABLE tracker.document (
    id uuid CONSTRAINT document_id_pkey PRIMARY KEY DEFAULT uuidv7(),
    title text NOT NULL,
    body text NOT NULL DEFAULT '',
    archived boolean NOT NULL DEFAULT false,
    row_version int4 NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL CONSTRAINT document_created_by_fkey REFERENCES platform."user" (id) ON DELETE RESTRICT,
    updated_at timestamptz NOT NULL,
    updated_by uuid NOT NULL CONSTRAINT document_updated_by_fkey REFERENCES platform."user" (id) ON DELETE RESTRICT,
    CONSTRAINT document_title_check CHECK (char_length(btrim(title)) >= 1),
    CONSTRAINT document_body_check CHECK (octet_length(body) <= 131072)
);
CREATE INDEX document_id_title_idx ON tracker.document (title, id);
CREATE INDEX document_id_updated_at_idx ON tracker.document (updated_at, id);

CREATE TABLE tracker.issue (
    id uuid CONSTRAINT issue_id_pkey PRIMARY KEY DEFAULT uuidv7(),
    number text NOT NULL CONSTRAINT issue_number_key UNIQUE,
    title text NOT NULL,
    type_id int4 NOT NULL CONSTRAINT issue_type_id_fkey REFERENCES tracker.issue_type (id),
    status_id int4 NOT NULL CONSTRAINT issue_status_id_fkey REFERENCES tracker.issue_status (id),
    priority_id int4 NOT NULL CONSTRAINT issue_priority_id_fkey REFERENCES tracker.issue_priority (id),
    description text NOT NULL DEFAULT '',
    acceptance_criteria text NOT NULL DEFAULT '',
    assignee_id uuid CONSTRAINT issue_assignee_id_fkey REFERENCES platform."user" (id) ON DELETE RESTRICT,
    parent_id uuid CONSTRAINT issue_parent_id_fkey REFERENCES tracker.issue (id),
    app text,
    scheduled_start_at timestamptz,
    scheduled_end_at timestamptz,
    actual_start_at timestamptz,
    actual_end_at timestamptz,
    row_version int4 NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL CONSTRAINT issue_created_by_fkey REFERENCES platform."user" (id) ON DELETE RESTRICT,
    updated_at timestamptz NOT NULL,
    updated_by uuid NOT NULL CONSTRAINT issue_updated_by_fkey REFERENCES platform."user" (id) ON DELETE RESTRICT,
    CONSTRAINT issue_title_check CHECK (char_length(btrim(title)) >= 1),
    CONSTRAINT issue_description_check CHECK (octet_length(description) <= 65536),
    CONSTRAINT issue_acceptance_criteria_check CHECK (octet_length(acceptance_criteria) <= 65536),
    CONSTRAINT issue_app_check CHECK (octet_length(app) <= 40),
    CONSTRAINT issue_id_parent_id_check CHECK (parent_id <> id),
    CONSTRAINT issue_scheduled_start_at_scheduled_end_at_check CHECK (scheduled_end_at >= scheduled_start_at),
    CONSTRAINT issue_actual_start_at_actual_end_at_check CHECK (actual_end_at >= actual_start_at)
);
CREATE INDEX issue_parent_id_idx ON tracker.issue (parent_id);
CREATE INDEX issue_assignee_id_idx ON tracker.issue (assignee_id);
CREATE INDEX issue_status_id_idx ON tracker.issue (status_id);
CREATE INDEX issue_app_idx ON tracker.issue (app);

CREATE TABLE tracker.issue_position (
    id uuid CONSTRAINT issue_position_id_pkey PRIMARY KEY
        CONSTRAINT issue_position_id_fkey REFERENCES tracker.issue (id),
    position int8 NOT NULL CONSTRAINT issue_position_position_check CHECK (position >= 1)
);
CREATE INDEX issue_position_id_position_idx ON tracker.issue_position (position, id);

CREATE TABLE tracker.issue_dependency (
    id uuid CONSTRAINT issue_dependency_id_pkey PRIMARY KEY DEFAULT uuidv7(),
    blocker_id uuid NOT NULL CONSTRAINT issue_dependency_blocker_id_fkey REFERENCES tracker.issue (id),
    blocked_id uuid NOT NULL CONSTRAINT issue_dependency_blocked_id_fkey REFERENCES tracker.issue (id),
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL CONSTRAINT issue_dependency_created_by_fkey REFERENCES platform."user" (id) ON DELETE RESTRICT,
    CONSTRAINT issue_dependency_blocker_id_blocked_id_key UNIQUE (blocker_id, blocked_id),
    CONSTRAINT issue_dependency_blocker_id_blocked_id_check CHECK (blocker_id <> blocked_id)
);
CREATE INDEX issue_dependency_blocked_id_idx ON tracker.issue_dependency (blocked_id);

CREATE TABLE tracker.issue_document (
    id uuid CONSTRAINT issue_document_id_pkey PRIMARY KEY DEFAULT uuidv7(),
    issue_id uuid NOT NULL CONSTRAINT issue_document_issue_id_fkey REFERENCES tracker.issue (id),
    document_id uuid NOT NULL CONSTRAINT issue_document_document_id_fkey REFERENCES tracker.document (id),
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL CONSTRAINT issue_document_created_by_fkey REFERENCES platform."user" (id) ON DELETE RESTRICT,
    CONSTRAINT issue_document_issue_id_document_id_key UNIQUE (issue_id, document_id)
);
CREATE INDEX issue_document_document_id_idx ON tracker.issue_document (document_id);

CREATE TABLE tracker.issue_comment (
    id uuid CONSTRAINT issue_comment_id_pkey PRIMARY KEY DEFAULT uuidv7(),
    issue_id uuid NOT NULL CONSTRAINT issue_comment_issue_id_fkey REFERENCES tracker.issue (id),
    body text NOT NULL,
    row_version int4 NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL CONSTRAINT issue_comment_created_by_fkey REFERENCES platform."user" (id) ON DELETE RESTRICT,
    updated_at timestamptz NOT NULL,
    updated_by uuid NOT NULL CONSTRAINT issue_comment_updated_by_fkey REFERENCES platform."user" (id) ON DELETE RESTRICT,
    CONSTRAINT issue_comment_body_check CHECK (char_length(btrim(body)) >= 1)
);
CREATE INDEX issue_comment_issue_id_idx ON tracker.issue_comment (issue_id);
CREATE INDEX issue_comment_id_created_at_idx ON tracker.issue_comment (created_at, id);

CREATE TABLE tracker.issue_file (
    id uuid CONSTRAINT issue_file_id_pkey PRIMARY KEY DEFAULT uuidv7(),
    issue_id uuid NOT NULL CONSTRAINT issue_file_issue_id_fkey REFERENCES tracker.issue (id),
    file_id uuid NOT NULL CONSTRAINT issue_file_file_id_fkey REFERENCES platform.file (id) ON DELETE RESTRICT,
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL CONSTRAINT issue_file_created_by_fkey REFERENCES platform."user" (id) ON DELETE RESTRICT,
    CONSTRAINT issue_file_issue_id_file_id_key UNIQUE (issue_id, file_id)
);
CREATE INDEX issue_file_file_id_idx ON tracker.issue_file (file_id);

INSERT INTO tracker.issue_type (code, name, sort_order) VALUES
    ('epic', 'Epic', 1), ('milestone', 'Milestone', 2), ('feature', 'Feature', 3), ('task', 'Task', 4), ('bug', 'Bug', 5);
INSERT INTO tracker.issue_status (code, name, sort_order, content_required, closed, completed) VALUES
    ('backlog', 'Backlog', 1, false, false, false),
    ('ready', 'Ready', 2, true, false, false),
    ('in_progress', 'In progress', 3, true, false, false),
    ('review', 'Review', 4, true, false, false),
    ('done', 'Done', 5, true, true, true),
    ('cancelled', 'Cancelled', 6, false, true, false);
INSERT INTO tracker.issue_priority (code, name, sort_order) VALUES
    ('urgent', 'Urgent', 1), ('high', 'High', 2), ('normal', 'Normal', 3), ('low', 'Low', 4);
```

Seeds are INSERT statements in the migration; only the unstamped lookups are seeded. Example work records are created through the routes, by the tests and by `cargo xtask tracker-example-data` (§11).

### 4.1 Model declarations (`wamn.k`)

| Model | `audit_log` | Other |
|---|---|---|
| `issue` | 4 stamp columns, `unlimited` | `min_lengths = {title = 1}`; no generated `create`/`update` |
| `document` | 4 stamp columns, `unlimited` | `min_lengths = {title = 1}`; generated `get`, `query`, `create`, `update`, `revision_field = "row_version"` |
| `issue_comment` | 4 stamp columns, `unlimited` | `min_lengths = {body = 1}`; generated `get`, `query`, `create`, `update` |
| `issue_dependency`, `issue_document`, `issue_file` | `created_at`, `created_by`, `unlimited` | `delete_mode = "hard"`; no generated operations |
| `issue_position` | `columns = []`, `none` | no generated operations; written only by `issue.open` and `issue.reorder` |
| `issue_type`, `issue_status`, `issue_priority` | `columns = []`, `none` | generated `get`, `query`; default sort `sort_order` |

- **Connection** `files = {interface = "wasmcloud:blobstore/blobstore@0.1.0", mode = "write"}`: the file store, a `gcs` connection bound by name in the environment document (`docs/architecture/data-access.md`, file storage). No component lists it; the package-level declaration serves the native file route (§6.4).
- **Sequence** `issue`, pattern `ISS{seq:n,width=6}`. `issue.number` has no `number` field metadata: command SQL may not write a numbered field (`crates/codegen/src/generate/numbering.rs::refuse_supplied_fields`). `issue.open` calls `sequences::issue::next` and binds the value. Gaps in numbers are acceptable.
- **Bounds not in SQL.** `issue.title`, `document.title` ≤ 512 bytes; `issue_comment.body` ≤ 16 KiB. Command code and the generated-mutation overrides (`crates/codegen/src/generate/component.rs`) refuse longer values with the field-level `invalid_input`. All sizes are decoded UTF-8 bytes; no truncation. A request also fits the 1 MiB body bound.
- **Default sort.** Every model declares `default_sort = {field, direction}` (`crates/codegen/kcl/manifest/manifest.k::Model`). The field is non-null and not float, bytes or json; a generated `query` lists it among its sorts; `id` breaks ties; limit 1..100, default 100 (`crates/codegen/src/generate/validation.rs`).

  | Model | Default sort | Other sorts |
  |---|---|---|
  | `issue_type`, `issue_status`, `issue_priority` | `sort_order` ASC | `name` |
  | `document` | `title` ASC | `updated_at` |
  | `issue_comment` | `created_at` ASC | — |
  | `issue` | `created_at` ASC | no generated `query` |
  | `issue_position` | `position` ASC | no generated `query` |
  | `issue_dependency`, `issue_document`, `issue_file` | `created_at` ASC | no generated `query` |

- **Generated document writes.** Create takes the caller's UUIDv7 `id`. Writable on update: `title`, `body`, `archived`. No generated delete.
- **Generated comment writes.** `issue_comment.create` takes `id`, `issue_id`, `body`. `issue_comment.update` writes `body` only, under its own `row_version`. A comment never changes its issue's revision. Editing is by permission, not authorship; the comment list shows "edited by <user>" when `updated_at` is later than `created_at`.

## 5. Operations

Operations are named `<model>.<action>`. A permission is granted by the operation's stable reference, not its name (`docs/architecture/execution.md`):

- Tracker operations: `wamn-issue-tracker:<model>/<action>`, with hyphens for underscores. `issue.add_dependency` is `wamn-issue-tracker:issue/add-dependency`.
- Host routes: `wamn-control:<model>/<action>`. `user.lookup` is `wamn-control:user/lookup`.

### 5.1 Commands

All authored commands: `idempotent_by = "claim"`, `transaction = "explicit_per_input"`, `envelope = {minimum = 1, maximum = 1}`. Revision and eligibility checks run before no-op handling; an eligible no-op keeps the revision and refuses nothing. A refused command changes nothing.

| Command | Input | Rules |
|---|---|---|
| `issue.open` | title, type, optional description, acceptance criteria, priority, assignee, parent, app, the four dates | Status `backlog`; priority default `normal`; number from the sequence; position at the end; parent depth ≤ 16 |
| `issue.edit` | id, `expected_row_version`, and only the fields to change. Required fields (title, type, priority, description, acceptance criteria) are `option<T>`: absent keeps, a value sets. Nullable fields (assignee, parent, app, the four dates) are `option<option<T>>`: absent keeps, `null` clears, a value sets (`crates/engine/src/operation/json.rs::decode`) | Content check when the current status is `content_required`; parent change runs the hierarchy checks |
| `issue.status_change` | id, `expected_row_version`, status | Content check when the new status is `content_required` |
| `issue.reorder` | id, exactly one of `before_id`, `after_id` | §3.3; writes `issue_position` only |
| `issue.add_dependency` | `blocker_id`, `blocked_id` | No self, no duplicate, no cycle |
| `issue.remove_dependency` | `blocker_id`, `blocked_id` | Deletes the row; `not_found` if absent |
| `issue.link_document` | `issue_id`, `document_id` | Duplicate pair refuses |
| `issue.unlink_document` | `issue_id`, `document_id` | Deletes the row; `not_found` if absent |
| `issue.attach_file` | `issue_id`, `file_id` | Duplicate pair refuses; the file is uploaded first with `file.put` (binding `files`) |
| `issue.detach_file` | `issue_id`, `file_id` | Deletes the link, not the file; `not_found` if absent. The UI then offers to delete the file with `file.delete`, which the platform refuses (`file_referenced`) while another issue links it. A file whose attach failed is deleted the same way |

- **Graph lock.** `issue.open`, `issue.edit` with a parent change, `issue.reorder` and `issue.add_dependency` first run `SELECT 1 AS locked FROM pg_advisory_xact_lock(hashtextextended('wamn_issue_tracker', 0))` as its own statement. `issue.remove_dependency` takes no lock: removing an edge cannot create a cycle. The next statement validates and writes on a fresh READ COMMITTED snapshot (`docs/architecture/data-access.md`, "A parent lock precedes a fresh read").
- **Parent check.** Setting parent P on issue X walks up from P with `WITH RECURSIVE ... UNION`. Refuse `hierarchy_cycle` when the walk reaches X. Refuse `hierarchy_too_deep` when depth(P) + height(X) > 16. Both count from 1: a root has depth 1, an issue without children has height 1. `UNION` drops repeated rows, so every walk ends.
- **Dependency check.** Adding blocker B → blocked D walks forward from D over existing edges. Refuse `dependency_cycle` when the walk reaches B. No size bound: the walk is complete and bounded by the edge count.
- **Assignee.** The foreign key checks that the user exists. The verification database holds only `platform."user" (id)` (`crates/codegen/src/build_database.rs`), so command SQL cannot check user type or `active`; the UI offers only active users of type `user`.
- **App.** `issue.open` and `issue.edit` check `app` against the AppName pattern in one shared function and return `invalid_input` for `app`. SQL bounds only its length. The function copies the grammar that `crates/registry/src/env_app.rs` owns.
- Errors are authored WIT cases: `stale_revision` (with `expected-row-version`, `observed-row-version`), `content_required`, `hierarchy_cycle`, `hierarchy_too_deep`, `dependency_cycle`, `duplicate`, `not_found` (the target issue), `invalid_reference` (with the field name: type, status, priority, assignee, parent, document, file). A reference that does not exist returns `invalid_reference` with its field. A value that fails a date or app check returns `invalid_input` with its field. The command handlers return both; neither is declared in `constraint_errors`, which takes one constraint per error, a `constraint` detail and no reserved error (`crates/package/src/manifest.rs::validate_custom_operation_errors`).

### 5.2 Reads

| Read | Type | Result |
|---|---|---|
| `issue.get` | generated | One issue row |
| `issue.list` | authored, `bounded_list` | Issue summaries (below) |
| `issue.ancestors` | authored, `bounded_list` | Ancestor path, root first; ≤ 15 rows |
| `issue.blocker_summary` | authored, `bounded_list` | Counts of one issue's blockers by type and status, from SQL over all of them |
| `issue.documents` | authored, `bounded_list` | Documents linked to one issue; at most 100 per page with a row cursor |
| `document.issues` | authored, `bounded_list` | Issues linked to one document; at most 100 per page with a row cursor |
| `issue.files` | authored, `bounded_list` | File ids attached to one issue, with `created_at`, `created_by`; at most 100 per page with a row cursor; names from `file.lookup` (§6.2), one call per page, skipped when the page is empty |
| `document.get`, `document.query`, `issue_comment.get`, `issue_comment.query` | generated | Paged by the §4.1 sorts; title search uses the generated `search` |
| `issue_type.get`, `.query`; `issue_status.get`, `.query`; `issue_priority.get`, `.query` | generated | Default sort `sort_order`; selects use it |

**`issue.list`**

- Filters: `search` (number or title, literal, any case), `status_ids`, `type_ids`, `priority_ids`, `app`, `assignee_id`, `blocks` (the issues that block one given issue), `blocked_by` (the issues that one given issue blocks), `unassigned`, `parent_id`, `roots_only`, `leaves_only`, `ready_to_start`, `blocked`, `include_closed`.
- Presets in the UI: Ready to start, Blocked, In progress, Review, Assigned to me, All. A preset is a fixed set of filters.
- Order: `manual` = `(position, id)`; `priority` = `(priority.sort_order, position, id)`.
- Row: id, number, title, type, status, priority (codes and names), app, assignee id, parent id and number, the four dates, direct-child counts (open, done, cancelled), unsatisfied-blocker count, `row_version`, `cursor`.
- Paging: an app-owned opaque `cursor` on each row and an `after_cursor` input. The cursor carries a version and the order; a cursor from another order refuses. Default 50, maximum 100, enforced in SQL and the handler. Filter and order before the limit. A short page ends the traversal. A reorder between pages can change membership; the UI refreshes after planning edits.
- Children of one issue: `issue.list` with `parent_id`. There is no whole-tree read.
- Dependencies of one issue X: `issue.list` with `blocks` = X returns the issues that block X; with `blocked_by` = X it returns the issues X blocks. Each is a separate filter and a separate call. Direct dependencies only.

### 5.3 Roles

Role names are lowercase slugs: letters, digits, `-` (`crates/role/src/role.rs::require_role`). An admin creates a role with `role.create`, grants each permission with `permission.grant` and assigns the role with `user_role.grant`. The package README lists the references to grant, as `apps/wamn_inventory/README.md` does. It documents two roles:

| Role | Holds |
|---|---|
| `tracker-reader` | Every read in §5.2, `user.lookup`, `file.get`, `file.lookup` |
| `tracker-editor` | `tracker-reader`'s operations, every command, generated `create`/`update` of document and issue comment, `file.put`, `file.delete` |

Each entry is granted by its reference (§5). Assigning an issue to a user grants no permission.

## 6. Platform changes

### 6.1 `user.lookup`

The app route `user.list` is `Admin` only (`crates/routes/src/host_route.rs`, route `user.list`). Tracker users need names for the assignee picker and for display.

| Part | Requirement |
|---|---|
| Route | App host route `user.lookup`, authority `Granted`, `Get`, no input. Declared in `crates/routes/src/host_route.rs`, served in `services/host/src/host/app_route.rs::serve`. |
| Result | `{users: [{id, type, email, display_name?, active}]}`: every `platform."user"` row of the project, including inactive rows and every type, ordered by `email, id`. No paging, as `user.list`. |
| SQL | Beside `USER_LIST_SQL` in `crates/authentication/src/administration/sql.rs`; no role join. |
| Client | `cargo xtask platform-ui-openapi` regenerates `app.openapi.json`; the tracker web package generates its host route types from it. |
| Cost | `services/host` links `wamn-routes`: the host image rebuilds. Batch it with other platform work; it ships with the next platform build. |

User administration stays under its current permissions. Backend slices and self-assignment do not wait for this.

### 6.2 `file.lookup`

The verification database holds only `platform.file (id)` (`crates/codegen/src/build_database.rs`), so authored SQL cannot read a file's name, media type or size. The file routes are `file.put`, `file.get`, `file.delete`, `file.expose` (`crates/routes/src/host_route.rs`); none lists metadata.

| Part | Requirement |
|---|---|
| Route | App host route `file.lookup`, authority `Granted`, `Get`, input `ids` (1..100 uuids). Beside the `file.*` routes; served in `services/host/src/host/app_route.rs::serve`. |
| Result | `{files: [{id, name, media_type, size, created_at}]}` for the given ids of the calling app. Unknown ids are omitted. |
| Cost | Host image rebuild; ships with `user.lookup`. |

### 6.3 Nested option in authored input

An authored input field of type `option<option<T>>` keeps both levels: absent keeps, `null` clears, a value sets. This is the rule the generated update already follows (`crates/codegen/src/generate/data.rs`). The fix starts at `crates/codegen/src/authored_wit.rs::read_field` and `crates/codegen/src/generate/adapter.rs::emit_tree_validation`. The wire stays as §5.1 says; there are no clear flags. An authored `option<T>` input is optional in the published schema.

### 6.4 Package-level file store

The package declares `files` in `connections`, and no component lists it. Component admission (`normalize_connections`) does not change, and no component makes a blobstore call for it. The build accepts a package connection that no component lists; the release configuration carries it, in its own list. `crates/plugin/src/blobstore/file_route.rs::declares_store` accepts the package-level declaration. The environment binding for the alias `files` is still required.

### 6.5 Exact filter on a non-text field

The generated query accepts an exact filter on every column type the build admits. Today `crates/codegen/src/generate/data.rs` binds `FilterMatch::Exact` as text values only, so an exact filter on `document.archived` does not compile. `document.query` declares its `archived` filter once this lands.

## 7. UI

The tracker has its own web client: `apps/wamn_issue_tracker/web/`, built and uploaded as the package's web artifact. It uses `@wamn/web-runtime` for calls and the session, `@wfe/shell` for layout and wfe components. The platform UI (`apps/platform_ui`) is the org control client; its shell is not shared with applications.

### 7.1 Web package

The web package follows `apps/platform_ui`: its scripts, Vite settings and types-only OpenAPI generation. It is the first application web package on main. It differs in these points:

- `web/package.json` carries a `version`. `wamn web build` reads it and runs `pnpm run build` in `web/` (`crates/release/src/web_artifact.rs`).
- `index.html` carries `<!--wamn-app-base-->` in `<head>`. Web replaces it with `<base href="/<project>/<app>/">` (`services/web/src/lib.rs::APP_BASE_MARKER`). Vite uses `base: "./"`, so built asset paths resolve under that base.
- Types come from two documents: the package's `generated/openapi.json` (from `wamn build`) and the host app routes `app.openapi.json` (from `cargo xtask platform-ui-openapi`). Calls go through `@wamn/web-runtime` `callOperation`.
- The build also writes a map from operation name to its permission reference, taken from `operationId` in the two documents (§7.2). Permission display reads it at runtime.
- The entry uses `createTransport`, `keepSession` (its `SessionState` carries `userId` from the token `sub`) and `@wfe/shell` `defineShell`/`ShellView` with the §7.2 routes.
- `wamn.k` declares `client_package = {name = "wamn-issue-tracker"}`, the same name as the app (`crates/codegen/kcl/manifest/manifest.k::ClientPackage`).
- `apps/wamn_issue_tracker/web` joins `pnpm-workspace.yaml`. Generated files are not committed and never edited by hand.

### 7.2 Routes

**Permission display.**

- Each route and each action declares the operation it calls. The generated types check that the operation exists.
- At start the client calls `permission.mine` (app host route, `Member`). It returns `{admin, permissions}`; `permissions` holds stable references. The client builds `holds(operation) = admin || permissions.includes(reference of operation)`.
- An operation's reference is its `operationId` with the final `@version` removed (`crates/package/src/route_identity.rs::sealed_operation_reference`). The package's `generated/openapi.json` and the host's `app.openapi.json` both carry `operationId`. No platform change is needed.
- `file.put` is a native route and is not in the host document. The upload action declares `wamn-control:file/put` itself.
- Navigation hides routes the user does not hold. Detail and list actions hide commands the user does not hold. Disabled means a state rule (for example an archived document), never a missing permission.
- A refusal shows its message and reloads `permission.mine`; grants can change during a session.
- Hiding is display only. The server authorizes every call (I14).

| Section | Path | Operation | Screen |
|---|---|---|---|
| Work | `/issues` | `issue.list` | Issue table, presets, filters (including `blocks` and `blocked_by`), search, manual or priority order, reorder controls |
| Work | `/board` | `issue.list` | Status board (wfe Kanban), one column per open status. Each column is its own `issue.list` call filtered to that status, paged with Load more; the board takes the same filters as the issue table; moving a card calls `issue.status_change` |
| Work | `/issues/new` | `issue.open` | New issue form; from a parent, prefilled child |
| Work | `/issues/:id` | `issue.get` | Detail: tabs Description, Acceptance, Children, Dependencies, Documents, Files, Comments |
| Plan | `/milestones` | `issue.list` | `issue.list` filtered to type `milestone`; each row opens the issue detail |
| Plan | `/documents` | `document.query` | Document list, title search, archived toggle |
| Plan | `/documents/:id` | `document.get` | Document editor, linked issues |

- Detail tab **Dependencies**: two lists from `issue.list`. "Blocked by" uses `blocks` = this issue; "Blocks" uses `blocked_by` = this issue. Both lists set include_closed, so done and cancelled blockers stay visible. A blocker shows as satisfied when its status has `completed` (§3.1). Each list links to `/issues` and `/board` with the same filter.
- Detail tab **Files**: pick the file with wfe `FileInput`; upload the bytes with `POST <app mount>/api/files?binding=files&name=<encoded name>` (authority `file.put`), then call `issue.attach_file` with the returned id; download with `GET <app mount>/api/files/<file_id>` (authority `file.get`); list with `issue.files` + `file.lookup`; detach with `issue.detach_file`. Web translates the mount path to the host path `/api/<app>/files` (`crates/plugin/src/blobstore/file_route.rs`, `docs/architecture/data-access.md`). The JSON `file.put` and `file.get` routes do not carry bytes.
- Detail actions: Edit, Status, Assign, Assign to me (`SessionState.userId`), Set parent, Add blocker, Link document, Comment.
- Children use wfe `TableDetailRow` to expand rows; children are paged with `issue.list`.
- Pickers (assignee, parent, blocker, document) use wfe `Combobox`. The assignee picker offers active users of type `user` from `user.lookup`; an inactive assignee still shows by name.
- Markdown fields edit in wfe `Textarea` and display with a wfe `MarkdownView`: CommonMark, raw HTML not rendered. This component is new wfe work: a wfe commit and a submodule bump of `web/wfe`.
- A `stale_revision` refusal keeps the user's text, shows the current server values and offers reload or reapply.
- Dates use wfe `DateTimePicker`, in the viewer's time zone from the browser, and are sent as UTC instants. Every shown date names its zone.
- **Colors.** No color column. The web package defines one CSS variable per lookup code, for light and dark themes, on top of the wfe theme tokens: `--tracker-type-<code>`, `--tracker-status-<code>`, `--tracker-priority-<code>` (for example `--tracker-status-in_progress`). Badges, board columns and pickers read them. Lookups are seeded and have no create or update, so the set of codes is fixed.

## 8. Build and deploy

The tracker is built locally and deployed to GCP like every WAMN application. Commands and flags are owned by `docs/operations/`: `development-loop.md`, `building.md`, `deployment.md`, `web-upload.md` and `gcp.md`. The package README gives the tracker's steps, as `apps/wamn_inventory/README.md` does.

| Value | Tracker |
|---|---|
| Package directory | `apps/wamn_issue_tracker` |
| Package id, build output | `wamn_issue_tracker`, `apps/target/wamn/wamn_issue_tracker` |
| App name | `wamn-issue-tracker` |
| Store connection | `files`, bound to a `gcs` connection in the environment document |
| Client pin | `client = {package = "wamn_issue_tracker", web = "<web digest>"}` on the app in the environment document |
| Web files | `clients/wamn_issue_tracker/<web digest hex>/` in the environment's web bucket |
| Environment | Not `disposable` (§1.1) |

The tracker is the first application with a web client, so two steps are new for an application:

- `wamn build` and `cargo xtask platform-ui-openapi` run before `wamn web build`; the web build reads both outputs (§7.1).
- The web artifact is pushed and uploaded, and its digest pinned in the environment document, before `wamn deploy`.

## 9. Invariants

| ID | Invariant |
|---|---|
| I1 | The parent graph is acyclic and no issue is deeper than 16 levels. |
| I2 | The dependency graph is acyclic, has no self-link and no duplicate pair. |
| I3 | An issue in a `content_required` status has nonblank description and acceptance criteria. |
| I4 | A status with `completed` is `closed`. |
| I5 | Blocked and ready-to-start are derived on read; nothing stores them. |
| I6 | No status, assignee or app change cascades through the hierarchy or dependencies. |
| I7 | `issue_position` holds dense ranks 1..N, one per issue, server-owned; `(position, id)` is the one shared order; a reorder writes no `issue` row. |
| I8 | Every content change bumps `row_version` once; a stale `expected_row_version` changes nothing. |
| I9 | Issues and documents are never deleted; only dependency, document-link and file-link rows are, and history keeps them. A linked file cannot be deleted. |
| I10 | Every actor and assignee column references `platform."user"`. |
| I11 | Size bounds hold on generated and authored paths, with no truncation. |
| I12 | Every operation is granted by its stable reference; assigning an issue grants nothing. |
| I13 | Every write that can break I1, I2 or I7 holds the tracker advisory lock and validates on a fresh snapshot. |
| I14 | The UI's permission display is display only. Every operation is authorized by the server on each call; a hidden action grants and refuses nothing. |

## 10. Acceptance tests

| ID | Test |
|---|---|
| T1 | Issues and several documents are created with no master record; a document links to several issues and lists them back. |
| T2 | Epic → feature → task is created, navigated and reparented. Self-parent, cycle and depth 17 refuse, including two concurrent reparents that would form a cycle. |
| T3 | Self, duplicate and cyclic dependencies refuse, including two concurrent adds that would form a cycle. |
| T4 | Order survives refresh and filters; priority order is separate; positions stay 1..N with no gaps or ties after any sequence of opens and moves. |
| T5 | A ready leaf with an unfinished blocker is not ready to start and shows that blocker; completing, cancelling, reopening or removing the blocker gives the §3.1 result on the next read. |
| T6 | Parent status never cascades; child counts are correct; cancelled and done are counted apart. |
| T7 | A milestone issue lists its blockers and counts them; closing a milestone or a parent leaves open work in the work views; a date entered in one time zone shows the same instant, with its zone named, in another. |
| T8 | A `tracker-editor` finds another user by name, assigns, and uses Assign to me; assignment grants nothing; an inactive assignee shows by name. |
| T9 | Concurrent edits, relationship changes, reorders and same-key retries keep their contracts; a refused command changes nothing; a comment edit never conflicts with an issue edit; a reorder never makes an edit stale. |
| T10 | The §11 example runs end to end as a journey through the routes. The deployed UI is checked by hand against the same example. On kind, step 4 of §11 is left out: kind has no file store (bead wamn-rj158). The manual UI check includes step 4. |
| T11 | Content and request bounds and permissions hold on generated and authored paths. |
| T12 | A `tracker-reader` sees no command actions; a direct command call by that user is refused; granting the command and reloading `permission.mine` shows it. |

Tests follow `apps/wamn_inventory`: a service test (`crates/codegen/tests/internal/inventory_live.rs`) and a journey (`tests/journey-tests/tests/inventory.rs`), at the levels in `docs/testing/strategy.md`. The web package has vitest tests, as `apps/platform_ui/test`. Main has no browser test tooling.

## 11. Inventory example

Acceptance data for a planned application named `inventory` in the hosting project. `cargo xtask tracker-example-data --app-url` loads the records and links through the routes, as `cargo xtask inventory-example-data` does (`xtask/src/inventory_example_data.rs`). The journey (T10) runs the numbered steps.

**Milestone issue: Inventory MVP**, in `ready`, blocked by the two features. Documents: **Identity and master data**, **Inventory command contracts**, **History and verification**.

| Issue | Type | Parent | Purpose |
|---|---|---|---|
| Inventory operations | Epic | — | Overall capability and scope |
| Open inventory | Feature | Inventory operations | Creation behavior and acceptance |
| Adjust inventory | Feature | Inventory operations | Quantity changes and depletion |
| Establish schema and seeds | Task | Inventory operations | Shared prerequisite |
| Implement adjustment | Task | Adjust inventory | Blocked by schema and seeds; links command contracts |
| Verify adjustment journey | Task | Adjust inventory | Blocked by implementation; verification criteria |
| Depleted inventory keeps the wrong status | Bug | Adjust inventory | Defect found in review |

```mermaid
flowchart TD
    E["Epic: Inventory operations"] -->|contains| F["Feature: Adjust inventory"]
    E -->|contains| S["Task: Schema and seeds"]
    F -->|contains| I["Task: Implement adjustment"]
    F -->|contains| T["Task: Verify adjustment"]
    S -->|blocks| I
    I -->|blocks| T
    D["Document: Command contracts"] -.->|specifies| F
    D -.->|informs| I
    F -->|blocks| M["Milestone: Inventory MVP"]
```

1. The planner refines the feature, links the specification, writes task acceptance criteria and orders the work. The implementation task is ready but blocked until the schema task is done.
2. The schema task completes; implementation enters Ready to start. The implementer assigns it, starts it and moves it to review with code and test links in comments.
3. Review finds the depletion defect. The reviewer opens a bug and makes it a blocker of the verification task, which keeps its status with the blocker visible.
4. The reviewer attaches a screenshot of the defect to the bug; another user downloads it (not on kind; see T10).
5. Fix and verification are accepted. The feature shows its completed children and is accepted explicitly. The Inventory MVP milestone shows which blockers remain open; when both features are done it enters Ready to start and is closed.

## 12. Implementation slices

| Slice | Scope | Invariants | Tests |
|---|---|---|---|
| A0 — Nested option | §6.3 codegen fix; A1 does not close before it | I8 (authored edit path) | Codegen test of absent, `null` and value |
| A1 — Records | Package, schema and seeds; `issue.open`, `issue.edit`, `issue.status_change` with the parent checks and the graph lock; generated document and comment operations; lookup queries; `issue.ancestors` | I1, I3, I4, I8, I10, I11, I12, I13 (parent) | T2, T11 |
| A2 — Relationships | `issue.add_dependency`, `issue.remove_dependency`, `issue.link_document`, `issue.unlink_document`, `issue.attach_file`, `issue.detach_file`; `issue.blocker_summary`, `issue.documents`, `document.issues`, `issue.files` | I2, I9, I13 | T1, T3 |
| A3 — Backlog | `issue.reorder`, `issue.list`; cursor | I5, I6, I7 | T4, T5, T6, T7 |
| A4 — Platform | `user.lookup` (§6.1), `file.lookup` (§6.2), package-level file store (§6.4) | I12 | T8 |
| A0b — Exact filter | §6.5 codegen fix; A5 depends on it | — | Codegen test of an exact filter on each admitted non-text type |
| A5 — UI | Web package (§7), `client_package`; wfe `MarkdownView`; permission display; depends on §6.4 and §6.5 | I14 | UI tests, T7 (time zone display), T12 |
| A6 — Acceptance | `cargo xtask tracker-example-data`; package README (permissions, roles, example data); journeys | all | T9, T10 |

The package layout follows `apps/wamn_inventory`. Each slice works end to end before the next. A4 may run beside A1–A3.

## 13. Facts on main this spec relies on

Only facts a design choice rests on.

| Concern | Fact | Shapes |
|---|---|---|
| Platform tables | The verification database holds only `platform.<table> (id)`, so application SQL cannot read user or file columns (`crates/codegen/src/build_database.rs`). | `user.lookup`, `file.lookup`; the assignee rule in §5.1 |
| Types | No `date` type (`crates/scalar/src/lib.rs::SqlValueType`). | Dates are `timestamptz` instants |
| Checks | One constraint name per column set, so a column set takes one check; `min_lengths` needs exactly `CHECK (char_length(btrim(col)) >= n)` (`crates/codegen/src/catalog.rs::validate_authored_name`, `docs/architecture/data-access.md`). | Size bounds on nonblank columns live in code (§4.1) |
| Column names | A column name that PostgreSQL would need quoted refuses (`crates/codegen/src/generate/validation.rs`). | `sort_order`, not `order` |
| Default sort | Every model declares `default_sort`; the field is non-null; `id` breaks ties (`crates/codegen/kcl/manifest/manifest.k::Model`). | The sort table in §4.1 |
| Numbering | Command SQL may not write a field with `number` metadata (`crates/codegen/src/generate/numbering.rs::refuse_supplied_fields`). | `issue.open` calls `sequences::issue::next` |
| Edit input | `option<option<T>>` separates absent, `null` and a value (`crates/engine/src/operation/json.rs::decode`). | `issue.edit` clears a field with `null`. The authored path needs §6.3. |
| Text checks | A CHECK with a quoted value on a text column must be `col IN ('a', ...)` (`crates/codegen/src/generate.rs::model_enum_fields`). | The app name pattern is checked in command code |
| Held operations | `permission.mine` returns the caller's `admin` flag and held stable references, through the same grant lookup as route authorization (`crates/authentication/src/authorization/store.rs::user_operation_permissions`). | Permission display (§7.2) |

## 14. Deferred

Time accounting and billing, support tickets, configurable workflows, sprints and velocity, estimates, resource planning, custom fields, dashboards, notifications, GitHub synchronization, automatic agent execution, cross-project rollups, specification approvals, live collaborative editing, time zone settings, an activity timeline over `issue_history`.
