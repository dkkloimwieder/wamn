# Data access

Migration SQL defines an application's schema.
`wamn-codegen` reads PostgreSQL into the catalog records in `wamn-schema`.
The compiler selects relations from the manifest and authored SQL before it reads their column types.
`wamn-codegen` owns authored declarations and their checks. It combines them with the schema description and SQL bytes to produce package artifacts. Catalog holds compiled release facts and does not depend on the compiler.
The schema description is derived output, not an editable schema language.
The generator's core transformation performs no filesystem, database, clock, or environment access.
The build describes its complete SQL corpus with SQLx before it emits consumers.
`wamn-scalar` owns the PostgreSQL type names used by the compiler, introspection and runtime.

## Schema ownership

Each package keeps one SQLx migration sequence for authored SQL and generated history SQL.
SQLx records each successful version and checksum.
Apply refuses changed checksums and missing applied versions.
A released migration never changes. A later change adds a migration.
Application migration declarations select qualified schemas.
Guest SQL names relations without schema qualification and uses the host-selected `search_path`.
Guest input cannot choose a database, schema, or database role.

The release pins one runtime schema per SQL-bearing application in each serving component's `runtime-schema` field.
Publication derives this schema from the application's models and internal relations, including models that use a base package's schema.
A SQL wrapper can name the base relations it uses as models owned by the base, with no model operations.
Those references select the base schema and leave table ownership with the base.
Declared SQL relations must use that same schema.
Publication refuses an application that spans multiple schemas.
The host binds the pinned schema before it opens the application's transactions, including transactions shared by composed members.
Two applications in one release each resolve unqualified SQL only in their own schema.
For a release without the field, the host uses its process-wide `WAMN_SCHEMA` fallback.

Package migrations run through SQLx under one restricted login for the project database.
PostgreSQL ownership and privileges govern their effects.
Project initialization installs an event trigger that refuses privilege changes by that login.
It covers `GRANT`, `REVOKE`, and `ALTER DEFAULT PRIVILEGES`, including commands inside routines.
The connection logs in directly as the migration role, so `RESET ROLE` keeps the same restricted identity.
Trusted catalog writes and grants use a separate connection.

Application baseline initialization takes a separate migration database connection.
An explicit SQL connection must use the restricted migration login and its own credentials.
The administrator connection prepares database privileges. It does not run package SQL.

The catalog reader reads tables and views. It no longer scans schemas to refuse routines, triggers, rules, policies, ACLs, unused types or standalone sequences.
Selected column types and generated properties must still fit the generated action.
A migration can opt out of a transaction with `-- no-transaction`.
Its SQL must support retries after partial execution.
PostgreSQL privileges restrict the schemas that the migration login can change.
The platform alone installs its declared extension list, `btree_gist` and `pg_stat_statements`, before application migration SQL.

Generated history migrations install record history triggers and tables.
The catalog reader skips them by name, as [record history](#record-history) describes.

Each project has its own CloudNativePG Cluster.
CloudNativePG creates the project database with `wamn_migration` as owner and installs extensions from the Database resource.
The worker connects as `wamn_migration` to install the platform schema before it applies migrations.
The other logins are `wamn_app_login`, `wamn_query_login`, `wamn_platform_login`, and `wamn_cdc`.
The runtime logins inherit the existing group roles.
Project role provisioning sets default privileges on the package migration login.
Its new tables grant SELECT, INSERT, UPDATE and DELETE to `wamn_app` and SELECT to `wamn_query`.
Its new sequences grant USAGE, SELECT and UPDATE to `wamn_app`.
The platform owner creates model schemas. Package apply explicitly grants USAGE on each model schema to both runtime roles.
It grants USAGE and CREATE on that schema to the migration login. These grants do not apply to future platform schemas.
The separate catalog connection creates platform-owned relations. The table and sequence defaults do not cover those relations.
CDC requires model schemas to exist. It prepares capture after package SQL runs.

The project database retains an immutable history in `platform.connection_event`.
The platform login can append events and read the history and its lookup tables.
Project administrators read the history through `connection.events`.
An event contains connection and actor IDs, generation, time, a type code, and an outcome code.

Each entity map records its relation OID, package, and entity.
Package apply refuses rebinding an existing relation OID to another package or entity.
Schema ownership does not grant runtime mutation authority.
An overlay reads exposed base fields and mutates its own fields through declared operations.
Base row creation, deletion, and business-field mutation require an explicit base operation or grant.

The platform owns grants and row policies separately from application DDL.
Applications cannot replace or weaken them.
PostgreSQL uses the authenticated database role for application row isolation.
[Connection authority](platform-services.md#invocation-and-connection-authority) states how the host selects the database and the credential of each authority class.
Control-store projections retain their separate project-targeted policies.
`wamn-plugin` supplies the host queue worker's actual `CURRENT_USER` membership query.
The native runtime refuses absent membership at the existing guest error boundary.

## Application declarations

`wamn.k` declares application choices that another source cannot determine exactly.
The generator supplies fixed protocol rules and rejects authored fields for them.
Receiving, Acme, and WMS use the same declaration format.

Every package under `apps/` authors its manifest in `wamn.k`, a KCL file, and `cargo xtask repo-lint` refuses a `wamn.json` at its root. Test fixtures outside `apps/` keep a hand-written `wamn.json`.
`wamn build` compiles it to `wamn.json` in the package's build output, and every reader reads that compiled file.
The author states a fact once, in the place that owns it.
The schema module fills authoring defaults, and generation adds each member that the table below marks derived, so the compiled file states what an authored `wamn.json` states.
The schema module and generation refuse a derived member that `wamn.k` states.
An optional key that the author does not write stays absent. To leave out a key that has a default, such as `connection`, the author sets it to `None`.

The following map covers the Receiving manifest fields and their nested declarations.
A schema fact describes the database. A permission or writable-field list selects authority over that database.
The generator compares those choices with the schema and SQL. It does not replace them with broader inferred authority.

| Declaration | Authoritative source and treatment |
| --- | --- |
| `package.id`, `package.version` | WAMN package identity. Cargo names an artifact and does not determine this coordinate. Retain. |
| `required_platform_policy_contract.id`, `.state` | WAMN policy requirement. Retain independently of migration shape. |
| `models.*.schema`, `.table`, `.owner` | Application relation selection and package ownership. PostgreSQL supplies the selected relation's schema. Retain selection and ownership. |
| `server_owned_fields`, `client_field_extensible` | Application exposure and extension policies. Database defaults do not determine these choices. Retain, except the stamp columns `created_at`, `created_by`, `updated_at` and `updated_by`: generation makes each one the table carries server-owned, and refuses a list that names one. |
| `enum_fields` | The compiler reads each text column's allowed values from PostgreSQL `CHECK` constraints of the form `CHECK (column IN ('a', ...))`. |
| `min_lengths` | Application value policy: the fewest characters that a text column holds after a trim. The generated typed export refuses a shorter value with `invalid_input` on its field. The author writes `CHECK (char_length(btrim(<column>)) >= <n>)` in a migration, and generation refuses the model without it. That CHECK is the database guard and never the answer, so no operation contract lists it. Retain. |
| `audit_log.columns`, `.retention` | Application history policy. Retain. |
| `operations` keys, `permission`, `writable_fields`, `revision_field`, `result` | Application operation, authority, revision, and result choices. Retain. |
| Create `values` | Application value policy for a new record: the subset of an `enum_fields` list that a create accepts. The generated input contract states it, and states the model list for every other enum field, so a client and the generated route schema offer only those values. Retain. |
| CRUD `error_details` | Generator-owned error vocabulary and details, derived from operation type and applicable database constraints. Remove from authored input. |
| `authored_sql.default`, `.variants[].field`, `.direction`, `.path` | Application selection of exact SQL for each supported ordering of a query that generation cannot write: one that joins, aggregates with `GROUP BY`, or windows with `OVER`. SQL files own statement bytes. Generation writes every variant of a query that its model's table alone answers from the declared filters, search and sort, and refuses `authored_sql` whose every variant reads only that table. Retain mappings for the others. |
| `filters[].field`, `sort.fields`, `.directions`, `pagination.default_sort`, `.tie_breaker`, `limit.default`, `.minimum`, `.maximum` | Application query bounds and selection. Retain within supported generator rules. |
| `filters[].match` | Application match mode of one filter. `exact` is the default and the contract leaves it unstated. `contains` and `prefix` match a part or the start of a text field with no `enum_fields` list. `range` takes one object with an optional inclusive `min` and `max`, on an int32, float64, numeric or timestamptz field. `is_null` takes one boolean on a nullable field: true keeps the empty rows. Generation refuses a mode on any other field. The generated query SQL implements the mode, and authored query SQL must implement the mode that its filter declares. Retain. |
| `filters[].required`, `filters[].default.last_days` | Application band of a query. Only a `range` filter on a timestamptz field can be required, and only a required filter has a default of at least one day. A read without the band reads the last `last_days` days, as of the statement. A read that sends the band states its `min`, and a band with no default is always sent. Retain. |
| `search.fields` | Application text fields of a query's server search. The request member `search` is one non-empty string, and a row matches if any field contains it in any case. Generation refuses a field that is not text, a repeated field, and an empty list. The search binds after the filters and before the cursor. Retain. |
| Filter `binding` (`json_array` for a list, `json_range` for a range, `json_boolean` for is-null), sort `max_fields`, pagination `type`, `.cursor`, and limit `invalid` | Fixed query protocol, including cursor version, canonical JSON, encoding, opacity, and refusal. Derive in generated contracts. |
| `internal_relations.*.schema`, `.table`, `.cdc` | Application relation selection and event-publication policy. PostgreSQL owns relation shape. Retain. |
| Custom operation `type`, `visibility`, `permission`, `connection` | Application operation exposure and authority selection. Retain. |
| `transaction`, `automatic_retry`, `idempotent_by` | Application transaction and replay choices. `idempotent_by: claim` is the whole declaration of a claim: the engine claims the key in the [write log](#the-write-log). Validation refuses a `claim` object. Retain. |
| `input.raw_body_maximum`, `.envelope.minimum`, `.maximum` | Application input bounds. A command that claims its key takes the public envelope, and the schema module fills a raw body of at most 1048576 bytes and 1 to 100 inputs. Written only to change. |
| `input.line.minimum`, `.maximum` | Application input bounds. Retain. |
| Input `item_semantics` and count-bound `invalid` | Fixed per-item outcomes and input refusal. Derive. |
| Custom input and result types | Write the request and result in WIT. Use enums for closed value lists. Use named aliases for UUIDs, numeric values and timestamps. Keep field labels and other display settings in KCL, keyed by WIT field name. The input policy names the WIT idempotency and request correlation fields where the operation uses them. |
| Custom errors | Write error cases and payloads in WIT. Keep constraint mappings and error display text in KCL. Each mapping or text entry names a WIT error. |
| `relations[].schema`, `.table`, `.select_fields`, `.insert_fields`, `.update_fields`, `.delete`, `.lock` | SQL authority. The SQL owns what a statement reads, writes, locks and deletes, so generation derives each relation from the statements over the tables of the package's own schemas and writes it into the compiled manifest. The compiler describes the statement with SQLx and classifies its transaction needs. Derive. |
| `relations[].constraints` | The constraints a statement relies on: each one its SQL names in `ON CONFLICT ON CONSTRAINT`, and each one `constraint_errors` maps, on the reached relation that defines it. Derive. |
| `statements` | Each entry names a statement, its fetch class and its ordered binds. The operation and statement names set the path, such as `query/widget/list/list.sql`. Commands and event handlers use `command/`. |
| Statement type checks | Match each bind name to a WIT input field. SQLx checks its type. If the handler computes a bind with no matching input, SQLx gives its type and the bind must be non-null. SQLx describes result columns. If SQLx cannot tell whether a column is nullable, give it an alias such as `"total!"` or `"note?"`. Use real SQL casts to set result types. |
| `connections` | Map each application alias to an integration code and a `read` or `write` mode. PostgreSQL stays outside this map. |
| `components` keys | Component grouping. Cargo artifact names do not determine operation grouping. |
| `components.*.connections` | External connection aliases available to every operation of the component. The singular operation field `connection` names the SQL connection. |
| `targets` | The target types a package runs on: `cloud` or `local`. The default is `cloud`. Generation refuses a package with models that lists `local`. Retain. |
| `sequences.*.pattern`, `.callable` | Application numbering choices: the default pattern of a number sequence, and whether the package's commands call it. Generation parses each pattern with the one pattern parser. Retain. |
| `models.*.fields.*.number`, `.role` | Application choice of what fills a column. `number` names the sequence that numbers the field on insert. `role = "actor"` fills the field from the operation caller. Generated SQL fills both, so a write that supplies the field refuses. Retain. |

Compiled component metadata owns actual WIT imports and exports for runtime admission.
Those bytes exist after generation, so reading them to generate the same component creates a circular dependency.
The manifest does not duplicate native deployment replicas, credentials, database targets, or workload bindings.
Those facts remain with the existing deployment and binding owners.
Generation writes one world for the generated operations of a package, and an authored world includes it, as [generated operations](#generated-operations) states.
It does not change deployment representation.

## Generated SQL and contracts

Each package combines generated CRUD, lock, and mutation SQL with authored static query and projection SQL.
Package-owned typed accessors and registered operations expose that fixed set.
There is no universal runtime controller with unrestricted operation-ID authority over the database.
Command source uses generated accessors and named queries instead of adding unreviewed SQL strings.

The generator derives model WIT from the database schema and writes Rust adapters for model and custom operations.
Each package owns its contracts under `wit/` in its build output.
The build reads the authored WIT to compile the custom request, result and error contracts.
Separate operations over one table retain separate writable fields and permissions.

Generated exports validate typed input before calling a handler or an override.
Their `export_operation!` macro connects each application handler to typed `run`.
The host converts HTTP JSON from the WIT export type.
Known component calls keep typed values.
Revision inputs, returned revisions, and conflict revisions follow their declared integer type in JSON.
An `int32` uses a JSON number, and an `int64` uses a decimal string.
Database and WIT revision values remain numeric.
The `minimum`, `maximum`, and `observed` refusal details are decimal strings in WIT and JSON, spelled as a numeric value is and never as a float.
Custom operation WIT names the revision type. CRUD operations use their declared revision field.
Other integer fields follow the same rule.
The host converter preserves integers above JavaScript’s safe-integer limit.
Application handlers of custom operations retain business rules, transaction sequencing, and deliberate result transformations.

## Generated operations

A generated CRUD operation needs no authored Rust, WIT, route entry, or declaration entry.

Generated CRUD requires the client to supply a UUID key on create.
A UUID key that the database generates defaults to `uuidv7()`.
The build admits `uuidv7()`, `gen_random_uuid()`, and `CURRENT_TIMESTAMP` as default functions.
Integer keys (`int4` or `int8`) must be `GENERATED AS IDENTITY` or have a sequence `DEFAULT`.
The build refuses a plain integer key.
The database generates the integer id, and create returns it.
A request that supplies a database-generated id is refused.
Only database-generated keys can appear in `server_owned_fields`.

Offline creates with integer keys replay by the write log’s `request_id`, not by `id`, and the client learns the id from the reply.

Generation writes these files for each package. A path below is a logical path: the file lies at the same path, without `generated/`, in the package's build output `apps/target/wamn/<package>`, which Git does not hold.

1. `generated/data/<model>.rs` holds one data function for each operation of the model. The function parses the scalars, calls the generated accessor, and returns the one generated refusal type.
2. `wamn-guest::data_access::error` owns the shared refusal type and statement error translation. Each export translates it into its WIT error.
3. `generated/component/<model>.rs` holds one module for each operation. Its `Action` trait has a default `run` method. The application implements the trait on its component. It can override `run` and call `default_handle` from the override. The export validates input before it calls the override.
4. `generated/wit/world.wit` holds the world `<package>:generated/generated`, which exports every operation of the package and imports what those operations call.
5. The `deploy` section of `generated/wamn.json` holds route policy, input schemas and component declarations.
6. `generated/data/sequences.rs` holds `sequences::<name>::next` and `sequences::<name>::peek` for each sequence that the package declares `callable`. The package has no such file without a callable sequence.

The shared crate `wamn-guest` holds the keyset cursor, the query page, scalar parsers, and statement error translation.
The compiled `wamn.json` carries `compiled_operations`, including described statements and their transaction facts.
Readers borrow each operation through `wamn_catalog::operation_contract`. The compiler emits no contract files, source maps, or native verifier rows.
`generated/openapi.json` describes the published HTTP interface with OpenAPI 3.1. GET parameters carry separate JSON values.
Field schemas use the authored label as their `title` and carry the authored `description` when supplied.
If the author omits the label, the title is the field name with spaces in place of underscores.
Every list schema has a maximum. Generated exports enforce page and feed limits before they call application code.
A data crate includes `data/mod.rs` of its build output as its public module `generated`, through a path relative to the crate. The generated files include each other by paths relative to themselves.
A component includes `generated/component/mod.rs` in a module that names that data module `data`.
The fixture overlay has no data crate, so its component includes the data functions itself.

Place the authored world in `component/wit/authored.wit`. It includes the generated world.
Place each custom group in one file under `component/wit/deps/<package>/`. Leave out the package line. The build copies the file beside the generated `package.wit`.

The package declares custom HTTP exposure in `routes.operations`, keyed by its local operation name.
Each entry names an attachment id and path.
The compiler derives its schemas, sealed operation identity and definition hash.
Component declarations and attachments come only from the compiled output.
Package-local publication JSON is not an input.

### Operation references

The package version is authored once, as `package.version` in `wamn.k`.
A sealed operation id is `<package>:<interface>/<operation>@<version>`, for example `wamn-receiving:location/list@2.0.0`.
WIT packages, component worlds, contracts, the files under `generated/`, the clients, grants and the statement sets of the host carry the sealed id.

The compiler derives sealed identities from the package and base declarations.
Publication, admission and clients read those compiled facts.
Workflow nodes name a sibling and export in the application's workload.
A web page keys `onOpen` and `onFill` by the operation reference.
A test reads sealed identities through `wamn_test_infrastructure::operations`.

The manifest member `routes` sets how a generated route is published:

- `auth_modes` is the authentication modes of each route. It defaults to `["pat", "session"]`.
- `path_prefix` starts each path, such as `/acme`. It defaults to none.
- `id_prefix` starts each attachment id. It defaults to none, which gives `<model>-<action>-http`.

A query that names an undeclared sort refuses with `invalid_input` on the field `sort`.

Guests send SQL text and parameter values through `wamn:postgres@0.4.0`.
The `client` interface exposes dynamic `query` on the SELECT-only `wamn_query` login.
Each dynamic query runs in a host read transaction.
The `statements` interface lends the host operation transaction through `operation-transaction()`.
Its handle exposes `query` and `query-batch` on the `wamn_app` login.
The guest handle exposes no transaction completion methods.
Every composed member borrows the same operation transaction.

Developer rule: guest SQL never ends the host transaction. Do not issue `COMMIT`, `END` or `ROLLBACK` from guest SQL.
The host does not inspect SQL text. SQLx 0.9 keeps the protocol transaction status private.
The host keeps the xid returned by its identity insert.
At host commit, the finish statement requires that original xid through `wamn_authority.current_identity()`.
A missing identity or a replacement transaction fails the invocation, and the host discards the connection.
An early guest commit has already committed its partial work. Its claim stays open and becomes `outcome-unknown` under R3.
The old identity does not apply to later transactions. History triggers and row policies refuse statements with no identity.

Both query interfaces return column names, a stream of rows, and a closing result.
The caller consumes the rows, then awaits the closing result to learn whether the query succeeded.
Dropping the stream early aborts its query and destroys its connection.
The host buffers a bounded number of rows and applies the statement timeout.
It imposes no row limit.
Generated accessors carry their SQL bytes. The host resolves no statement names and stores no admitted statement sets.
Generation refuses PostgreSQL values that the production `wamn:postgres` type contract cannot represent.
The compiler stores described statement facts in the compiled operation description.

The generator default for a base package command is one SQL statement that validates and writes.
Review authored commands against the same rule. SQL returns the outcome and its details, and the guest maps them without repeating database predicates.

Two exceptions keep statements separate. A parent lock precedes a fresh read, as in Receiving `record_receipt`.
An operation that an overlay composes with a base operation also stays separate.
A CTE is a named query within a statement.
Under READ COMMITTED, a locking CTE retains the snapshot from before a lock wait. The next statement reads fresh data.

Dependent writes within one statement use `RETURNING` dependencies, because textual order does not order their execution.
This is a review rule and a generator default. It adds no build refusal.

A model that removes rows declares `delete_mode`, and only the package that owns the relation declares it.
The `delete` operation is a route, and it needs `delete_mode`. A model can declare `delete_mode` with no `delete` operation, when only its command SQL deletes rows.
A `hard` delete removes the row, and the record history keeps its contents in the `before` image of the delete entry.
A `tombstone` delete keeps the row and sets `deleted_at` and `deleted_by`.
Every generated read, every generated update, and a second delete then hide that row, so it behaves as `not_found`.
A tombstone model carries both reserved columns, and every other model carries neither.
Neither column is writable, because the delete statement sets both.
A hard delete of a row that another row still references refuses with `foreign_key_violation`, which names the inbound constraint.
No application foreign key declares `ON DELETE CASCADE`.

Authored command SQL can use `DELETE FROM` only on a model that declares `delete_mode: hard`.
The operation declares `delete: true` on that relation and names the columns that `WHERE` and `RETURNING` read in `select_fields`.
Generation derives these relation facts from the SQL once.
Projections and history tables refuse delete access.

The compiler emits SQL and checks it against committed SQLx descriptions before it writes the bindings.
A live refresh runs SQLx describe against the verification database and writes the evidence.
This includes authored SQL, each fixed list sort, and feed statements.
The build checks parameter counts and types, selected column names and types, and compatible nullability.
PostgreSQL plans determine whether a statement writes or locks rows.
A call to an authored routine counts as a write even when its plan has no write node.
Deployment support for routines is still incomplete.
The compiler generates no application grants and does not plan under derived grants.

Generated metadata binds schema requirements, platform-policy requirements, SQL identity, and generator provenance.
Publication and deployment record source commit attribution outside tracked generated bytes.
An unchanged overlay can remain compatible with an additive base when those requirements still hold.
A matching schema alone does not establish operation or business compatibility.

## Inputs, queries, and transactions

No network call runs while a database transaction is open: no mail send, HTTP request, Kubernetes API call or NATS request. Code makes such a call before the transaction begins or after it ends. The rule keeps row locks and pooled connections short, and it keeps a failed or slow remote call from deciding a commit. [Owner rule](../plan/review-restructure.md#fixed-constraints)

Create input omits server-owned identity, generated, revision, and audit fields.
Omission lets the declared database default apply, while explicit null requires a nullable writable field.
Update input preserves three states: absent means unchanged, null means SQL NULL, and a supplied value replaces the field.
A revision-controlled update or delete requires the expected revision.
An absent row returns `not_found`, and a changed revision returns `concurrency_conflict`.
A generated update increases the revision only when a supplied field differs from its current value.
A successful update returns the current revision, so a true no-op returns outcome `updated` with its unchanged revision.

Each outer item of a write carries its `request_id`. A read carries none, and its outcomes match its items by position.
For `per_input` commands, each item owns one transaction on one PostgreSQL connection.
The transaction resource never crosses a graph edge, and separate outer items have no shared atomicity.
An overlay command can call a base command within its transaction.
The overlay operation imports the base operation, and the overlay package pins the base by digest in `base_dependencies`.
The overlay build composes the overlay and its pinned base into one component, so the call is a component-model call with no host between.
The host requires the original caller to hold the overlay entry only. The base operation runs under the entry's authority.
The generated contracts carry ordinary typed values. Application code owns the transaction sequence and conditional business rules.

The host begins the item's transaction when the admitted operation declares one: a command with `transaction = explicit_per_input`, or a generated create, update or delete.
A command without SQL of its own can declare `transaction = explicit_per_input`, so an overlay command that only calls a base command still runs in one host transaction.
The base obtains its SQL handle through its own `operation-transaction()` import.

Acme's `acme.record_receipt` calls Receiving's `record_receipt` and then records its inspection in the same host transaction, under the existing purchase-order lock.
Acme claims the key under its own operation.
No inspection requirement produces no inspection row. An approved requirement permits the write. An unmet requirement rolls back the entire item.
Permitted direct Receiving calls retain base behavior.

The host owns begin, commit, rollback, and connection cleanup.
An error, trap, cancellation, or deadline destroys unfinished transaction state before another request can acquire the connection.
Queue lease renewal keeps a connection guard from the start of its transaction through commit or rollback.
Shutdown cancellation destroys that connection, so the pool cannot retain its open transaction or row locks.
The shared `finish_queue_transaction` function also guards the connection while commit or rollback awaits PostgreSQL.
OAuth refresh and the authorization callback commit a lease in the project token row and release the database connection before network I/O. A separate transaction verifies the claim and commits the token and event together.
Serialization and deadlock errors reach the caller without an automatic transaction retry.

### The write log

`platform.write_log` holds the idempotency record of every create, update, delete and command in one project database.
`deploy/sql/app-schema.sql` installs it, so no application migration names it.
It has no project column and no row policy, because the database is the project, and no record history: the rows the work writes carry the actor.
`wamn_app` holds `INSERT`, `SELECT`, `UPDATE (result)` and `DELETE` on it.
Its key is the claim operation without its `@version`, for example `wamn-wms:location/create`, and the idempotency key.
The key is the input field that the route's `idempotency` names: `idempotency_key` for a create, and `value.idempotency_key` for a command item.
An update, a delete, and any other route without a key field key each item by its `request_id`.

The concrete operation owner handles claims for each create, update, delete and command.
The PostgreSQL owner serves HTTP calls and workflow nodes. The edge owns its SQLx SQLite claims.
Generated application exports contain no claim implementation.
The operation boundary invokes each new item alone and returns stored results for completed keys.
For an operation with SQL, the host begins one transaction for each item, and the steps of that item run inside it:

1. The host opens the transaction with `BEGIN ISOLATION LEVEL READ COMMITTED`, because the retry below reads the row that another transaction committed.
2. The operation owner claims the key with an insert that does nothing on conflict. An uncommitted claim of another transaction makes the insert wait until that transaction ends.
3. If the insert claimed nothing, a committed claim holds the key. The operation owner reads its request and result. The same request answers the stored result, and another request answers `idempotency_conflict` with the detail `{field, intent}`. The host rolls back, so the retry runs no work.
4. If the insert claimed the key, the component does the work in the same transaction. The operation owner stores the result in the claim, and it commits with the work. A refusal rolls back, and the claim goes with it.

The host runs `BEGIN`, local session identity, and the write-log claim in that order before it runs the component.
After the component returns, the host runs the finish, the causation message when present, and `COMMIT` in that order.
SQLx runs each statement on the same connection.
The [execution path](execution.md#native-dispatch) describes the transaction.

Counter set and generated delete know their complete success result before the work.
The host stages that result and records it when the operation finishes.
The claim stays open until host commit, including when its result is known in advance.
The delete result is `{"value":{"outcome":"deleted"}}`.
A refusal still rolls back the work and the claim.

The component reaches that transaction with `wamn_postgres_statements::operation_transaction()` of `wamn:postgres` 0.4.0, and its data access takes the `Transaction`.
An operation without SQL claims in two steps on a host connection of its own: begin before the call, and finish after it.
An external-only claim command omits `transaction: explicit_per_input`.
Keep external calls outside SQL transactions as a development practice. Split SQL work and external calls into separate operations.
The host does not enforce this practice. Each operation receives the external connections declared by its component.
A begun claim has a null `result` until it finishes.
An unfinished claim answers `in-progress` until its age exceeds `MAX_HOST_CALL_DURATION` plus five seconds for clock skew, or 35 seconds in total.
After that boundary it answers `outcome-unknown`. A late completion can still record its result.
HTTP requests, integration exports and blob storage calls end at the invocation deadline.
A commit whose answer is lost also leaves its outcome unknown.

A refused item leaves no row, so its key is free again, and a later different request under that key does its work.
A retry that answers a stored result commits nothing, so no event publishes a second time.
A new id comes from its insert's `RETURNING`, and nothing mints an id before the work.
No application table implements or references the claim. The stored result names the rows that the work wrote, for example the `transaction_ids` of a WMS command.
The result row stays stored, so each retry returns the original success answer in full.
Record history pruning deletes claims older than 30 days, using `created_at`.
Its expiry statement lives in `crates/env/src/audit_retention.rs` and runs from `crates/env/src/prune_record_history.rs`.
This retention period exceeds the longest call by a wide margin.
A result can finish late within that period without a separate claim identifier.
The write log provides idempotency protection, which prevents repeated work for the same key.
Record history carries the actor and provides the audit.

The host also provides `wamn:operation/operation@0.1.0` for the separate route component.
The route component calls this interface before it invokes a Receiving operation.
The host binds its workload to a component in the loaded release before serving calls.
Only the route component imports `wamn:operation`.
The control-only entry links this interface without operation authority.
Its begin calls return `unknown-operation`, and its commit, rollback, and WAL calls return `not-begun`.
Package members that import `wamn:postgres/statements` need only the PostgreSQL WIT package path.
The `wamn:postgres@0.4.0` package has no dependency on `wamn:ingress`.

`begin-operation` takes the opaque caller handle from `authenticate`, the sealed operation id, an idempotency key, and request hash bytes.
The caller is optional only for an operation that registers no grant in the loaded release.
An absent caller on a granted operation returns `grant-denied`.
The host makes sure of the handle, release facts, and caller grant, then mints a delivery id.
It returns that id as `begun::new(string)` for the application's operation context.
The application reads the id and never supplies it.
The host binds the identity before it inserts the write-log claim in a new transaction for that operation.
The host stores the hash bytes unchanged and returns stored result text unchanged as `begun::finished` on replay.
The entry returns that text and runs no work. `finished` leaves no operation open, so another begin is allowed immediately.

The host projects each base route's operation id and idempotency key path through `wamn:ingress/routing@0.1.0`.
The server hashes the parsed request element with sorted object keys.
It leaves out `request_id` and the route's idempotency key field.
It preserves scalar spelling and array order before hashing and invocation.
The hash bytes retain the `sha256:` prefix of the canonical JSON digest.
Host routes and graph attachments carry no base-operation rules.
The route also carries the host operation deadline in milliseconds.
All items share that budget, and an unreached item claims no key.

`commit(result)` stores the application's JSON text without parsing it, emits the causation message, and commits the transaction.
The async `rollback()` call rolls back the open transaction, drops its claim, and stores no result.
The key is unclaimed again, so a retry runs the operation.
Rollback clears the open operation on success or refusal. Rollback without an open operation returns `not-begun`.
Dropping the Store rolls back unfinished work and clears its authority.
Only one operation can be open per Store.
A begin while one is open returns `already-begun` and leaves that operation open.
Commit clears the open operation on success or refusal. Any other refused begin leaves nothing open.
The next begin on the same Store is allowed, with its own transaction and delivery id.
Commit without a new open operation returns `not-begun`.
Member SQL handles borrow the same transaction. Guests cannot create or finish a transaction through the SQL interface.

The async `wal-position()` call returns `pg_current_wal_lsn()::text` on the open operation's connection.
It leaves the operation open and returns `not-begun` when no operation is open.
The call uses no separate connection or transaction.
A read operation calls `authorize` in place of `begin-operation`.
`authorize` takes the caller handle and the sealed operation id and makes sure of the caller and its grant.
It opens a host read transaction and claims no write-log key.
`finish-read` commits that transaction and records its delivery outcome.
`begin-operation` on a read operation returns `reads-claim-nothing`.
After `authorize`, `wal-position` reads the position on the open read transaction. The write calls `commit` and `rollback` return `not-begun`.
A read writes no causation message, so it does not invalidate a list tag.

The interface returns typed refusals for conflicts, unknown operations, denied grants, invalid callers and invalid lifecycle calls.
PostgreSQL failures carry `postgres(pg-error)`.
Unfinished claims return `in-progress` until the maximum call duration plus five seconds for clock skew, then `outcome-unknown`.
An unread commit answer also returns `outcome-unknown`.
The interface has no operator resolution state.

The request hash covers parsed JSON with sorted object keys.
It leaves out `request_id` and the route's key field.
The server preserves scalar spelling and array order before hashing and invocation.
A repeat with a different spelling or line order is an idempotency conflict.
The result is the answer body of the item, `{"value": ...}`, without its `request_id`.

Production-lease errors retain PostgreSQL's primary message and constraint name.
They omit `DETAIL` and `HINT`, which can include failing row values.
Run rows contain application JSON.
This rule matches platform identity errors. Primary messages remain verbatim.

Commands keep network effects outside transactions that hold database locks.
Post-commit work uses the [event path](platform-services.md#events).

A generated query returns its page as one result: its rows, and the keyset cursor that continues the read.
For a cursor, SQL compares the sort field and ID as one row, so a matching index starts at that cursor.
`wamn build` requires a `(field, id)` index for every allowed sort field, including the default.
It reads indexes across all package migrations and refuses a missing index with the operation, table, and exact `CREATE INDEX` line.
Its typed `run` export returns the page. The host converts it to a JSON outcome and retains the WAL position.
The generated `query` action declares a `limit` that defaults to 100 and accepts 1 to 100.
The query's typed export fills the default and refuses a limit below 1.
The entry refuses a limit above the declared maximum or the platform ceiling before the query runs.
An application query uses `query` on the handle from `statements.operation-transaction()`. The entry reads the WAL position on that connection.
The statement reads one row past the limit, and that row says whether a next read has rows.
A custom projection declares its result class and typed result fields, and no row or byte limit.
Its authored SQL decides how many rows it returns.
A custom projection or command admits the result classes `one`, `optional_one`, and `bounded_list`.
Generation refuses `page` on a custom operation, because `page` belongs to the generated `query` action.
No limit bounds the bytes of a result.
Each guest linear memory is capped at 256 MiB, and the statement timeout bounds the duration of a statement.
Unbounded JSON materialization is not a streaming or export interface.
Arbitrary project SQL remains subject to runtime authority and execution limits.
Compile-time validation for arbitrary project components remains enabled on demand.

1. Mutating base-owned business state goes through the base's exports (`data-access.md:61-62`). Reading or locking base relations through a member's SQL is allowed; Acme already locks `purchase_order` for its overlay-owned fields.
2. Exports test again their preconditions from the database. A sibling in the same store can forge any record it passes (separate memories, shared data), so typestate from a sibling is not proof.
3. Authorization is the ACL row for the entry, on both sides: required = {entry}, held = the role's rows. The call graph never adds to or subtracts from either. What the entry reaches is the author's responsibility and the admin's information.

Two ways to do it wrong: define the linker per request instead of per digest; or let members import different `wamn:postgres` versions, which would mean N ABIs. One version per release is the rule.

Composition preserves ordinary operation calls. Each callee obtains its SQL handle from its own import.
No transaction handle crosses a component boundary. Base-declared WIT imports remain ordinary dependencies.

Idempotency (ruled 2026-10-12): a key identifies one request to one operation. Acme's `record_receipt` has SQL of its own (the inspection statement), so it claims under its own operation, `acme.record_receipt`, as an ordinary `idempotent_by = claim` command with `transaction = explicit_per_input`. It no longer inherits Receiving's claim: `idempotent_by = {inherited = …}` (wamn.k:55,104) existed for the participant-era SQL-free orchestrator, and dies with it (Cleanup). Consequences, all accepted: (1) a key recorded through `receiving.record_receipt` and resubmitted through `acme.record_receipt` is a second request to a second operation — it runs, Acme's rules apply, and Receiving's row rules decide whether a second receipt exists; the base write entry in a client application is therefore not a routed target (authoring rule; ACL after C). (2) Participant-era keys stored under `receiving.record_receipt` are not replayed by Acme's entry at all; a retry through Acme runs again. Receiving and Acme are portfolio applications on wamn-dev with no production data. The request hash covers the canonical item without its request ID and caller key. `write_log` stays keyed (operation, idempotency\_key), operation versionless (app-schema.sql:630-632), so a retry across a release of the same operation answers the stored result. Cached replay across two entry points with different business rules is exactly what own-operation claims rule out.

The database is the project, so the log carries no `project_id` and no row policy. `wamn_app` gets `INSERT`, `SELECT` and `UPDATE (result)`, nothing else. No `user_id`: record history stamps the rows the work writes.

A second caller waits at step 2 for the whole of the first caller's work. A lock or statement timeout there ends the second caller's transaction; its item outcome is the platform's timeout refusal, and the client retries.

- `begin-operation` and `commit` exist only on the entry's import instance. No package member imports them: "read access but no transaction access" applied to the entry/member split. Publish refuses a member that imports them, and refuses an application that supplies its own `wasi:http/handler` export.
- The transaction is keyed by Store, never by member instance. Base and overlay share one invocation, one connection, one commit, and the overlay still sequences base-exported steps before, between and after its own as component-model calls. A package with its own database (analytics) gets its own connection and transaction, as today. A cross-application call is host-mediated through the router with no shared transaction, as today.
- Every member executes SQL through its borrowed host transaction.
- Authorization stays at publish; the only runtime test is the entry's grant, once, at `begin-operation` or at `authenticate`.
- The composed application's digest depends on its source bytes. The separate route component has its own digest pin.
- The guest supplies no trust data (ruled 2026-10-20 from the spike, `wamn-cbqzl`). The host mints the delivery id at `begin-operation`. `authenticate` returns an opaque caller handle, and `begin-operation` makes sure of it. The request hash and the result are the application's idempotency data, which the host stores without interpreting.

8. Resolved 2026-10-20: under A5 the component handles a batched request. The entry loops over the items and calls `begin-operation` and `commit` per item; the host sees single operations and never knows a batch exists. Per-item claims and transactions stay as today (an item failing does not roll back the others; a retry replays only unfinished keys). Whole-batch atomicity, if an operation wants it, is one begin with one key, declared by that operation's contract. Owner: batch semantics and error handling belong to the application, not the host; the response shapes (per-item errors in a 200, partial completion on a run failure) stay as the entry builds them today, and validate-all-before-run is kept.

The [write log](#the-write-log) section defines unfinished claim responses, late completion and retention.

## Numbering

A document number is a rendered text, such as `P-00000017`.
The guest renders each number with SQL in the operation transaction of the application.
A rolled-back number is not consumed, so a failure leaves no gap.

### Declaration

The package declares numbering in `wamn.k`:

- `sequences` names each number sequence and gives its default `pattern`. `callable = True` gives the package's commands the generated `sequences::<name>::next` and `peek`.
- `number = "<sequence>"` on a model field makes the generated insert fill that field with the next number.
- `role = "actor"` on a model field makes the generated insert fill it from `wamn_authority.current_principal_id()`. The generated update fills a field named `updated_by` in the same way and never changes another actor field.

An overlay is a model whose `owner` is another package. It inherits the owner's `number` and actor declarations, even when it declares no `fields`. The build reads them, and the sequence patterns, from the compiled manifest of the base build. The generated overlay insert numbers and stamps the inherited fields, and the generated overlay update fills an inherited `updated_by`.

Generation refuses these declarations:

- A pattern that does not parse, and a sequence name that is not an identifier.
- A field that names an undeclared sequence, a field that has both `number` and `role`, and a model with two numbered fields.
- A numbered field that is not `text`, `int32` or `int64`. An integer numbered field takes a bare `{seq:<counter>}` pattern only.
- An actor field that is not a `uuid` field named `created_by` or `updated_by`.
- A pattern key that is not a field of the numbered model. The field cannot be `bytes` or `json`, and the `create` operation must write it.
- A numbered key field, whether the client or the database supplies the id.
- A counter with `per=` on the key field of its model.
- A write that supplies a `number` or `actor` field, inherited or not, in a generated operation or in a custom operation statement.
- In an overlay, a numbered field, an actor field or a pattern key that the relation owner does not own, and a declaration or sequence pattern that differs from the owner's.
- A package with models that lists `local` in `targets`.

### Pattern

A pattern is literal text and tokens:

| Token | Meaning |
| --- | --- |
| `{seq:<counter>}` | One counter that never resets. |
| `{seq:<counter>,reset=<key>}` | The counter starts at 1 for each distinct key. |
| `{seq:<counter>,per=<key>}` | One value for each distinct key. The first call assigns it and later calls reuse it. |
| `width=N` or `0N` | The counter is padded to the width. A longer value is not cut. |
| `pad=C` | The pad character. The default is `0`. |
| `hex` | The counter renders in upper-case hex. |
| `{field:<name>}` | A field of the record, as text. |
| `{date:FMT}` | The transaction time as `YYYY`, `YY`, `MM`, `DD`, `WW` (ISO week), or `Q`. |

A `<key>` is a field of the record, another counter of the same pattern, or `date:FMT`.
Date parts use the `timezone` setting of the application target, and UTC when no setting exists.
When a pattern holds `WW`, its `YYYY` and `YY` parts, and its `reset=date:YYYY` and `reset=date:YY` keys, use the ISO year: the year that holds the ISO week.
For example, 2027-01-01 is in ISO week 53 of 2026, so it renders `2026` and `53`.
For example, `B{seq:batch,per=batch_id,width=4}-{seq:line,reset=batch,width=3}` gives `B0001-001` and `B0001-002` for the first batch.

### Rendering

The generated guest accessors call `wamn_postgres_statements::next_number` or `peek_number` with the existing operation transaction.
These library functions run SQL through that transaction. They have no host numbering import.
The SQL resolves the sequence through `wamn_authority.current_app()` and the sequence name.
The host stores the application's name from `env.yaml` in `platform.tx_identity.app`.
The identity function reads that protected row for the open transaction.
The functions read the stored pattern, so an edited pattern still applies.

The keys hold each value that the pattern names as text, or `None` for null.
The guest checks every required key before it advances a counter.
It checks the application's time zone through `platform.valid_timezone` before it formats a transaction date.
That predicate uses PostgreSQL's timezone operation and catches invalid input, so named zones, abbreviations and POSIX expressions keep their native meaning.
An invalid zone returns a recoverable refusal and leaves the transaction usable.
An absent setting uses UTC.
It takes counters in name order, after any counter that supplies their key.
An unkeyed or `reset=` counter calls `platform.bump_counter`.
A `per=` counter reads its key first and calls `platform.assign_counter` when the key is absent.
A peek reads the last issued values without a lock or a write.

The library returns these SQLSTATE values for refused inputs:

- `42704` for an unknown sequence of the application.
- `22023` for missing, empty or repeated keys, an invalid pattern, or an invalid time zone.
- `22004` for a null key.
- `P0002` when a counter issued no number.

A failed SQL statement aborts the operation transaction.
The generated callable accessors get the same host transaction through `operation-transaction`.
They take a key struct with the fields that the default pattern names.

### Counters

`platform.number_sequence` holds one row for each application and sequence name, with its pattern.
`platform.number_counter` holds one row for each sequence, counter, and key value.
Its `value` is the next value to render, and the key value `''` is the allocator row of a `per=` counter.
The application role has no write on `number_counter`.
Only the three counter functions of the platform schema write it.
They are `SECURITY DEFINER`, and each takes a sequence id.
The guest resolves that id with SQL using the host-bound application identity.

Env apply creates the `platform.number_sequence` row of each sequence that a package declares.
The row belongs to the application that the `apps` map of `env.yaml` names for the package.
Two packages of one application that declare one sequence with one default pattern share one row.
A row that exists keeps its pattern, so an edited pattern survives every apply.
Two packages of one application can declare one sequence name only with one default pattern.
If the patterns differ, env apply refuses before it writes anything, and the refusal names the application, the sequence, and the two packages.
The `apps` map of `env.yaml` decides which packages form one application.
The test reads only the package declarations, so a row with an edited pattern does not refuse.
`wamn dev --config env.yaml` deploys through the same control routes.
Environment apply creates the number sequence rows.

### Setting a counter

The application host route `number_counter.set` sets the next value of one counter.
A holder of `admin` can call it, and so can a role that holds the operation as a permission row.
The request names the application, the sequence, the counter, the key, and the value, and it carries a request id.
The application must be a name in the `apps` map, and the route answers `invalid_input` for another name.
The value is 1 or more.
The route runs in one operation transaction under the caller, claims the request id in the write log, and writes through `platform.set_counter` under the row lock.
A retry of a committed set answers the stored `next_number`.

Before it commits, the route renders the number that the next call would give.
It refuses when a record of the application already carries that number.
The records are the single-column unique text columns of the application's schemas.
It also refuses a `per=` counter, whose values never change.
The route answers `invalid_input`, `sequence_not_found`, `counter_not_found`, `counter_assigned_per_key`, `number_live`, or `idempotency_conflict`.

On Postgres the three platform functions, `bump_counter`, `assign_counter` and `set_counter`, are the only writers of `number_counter`.
The application role keeps no `UPDATE` on `number_counter`.
Each function takes a sequence id and refuses an id that is not a sequence.
Guest numbering SQL resolves the sequence through the protected transaction identity.
The counter-set host route validates the requested application against the release and resolves its sequence id.
Both use the host operation transaction. PostgreSQL privileges and row policies govern the SQL.
Dynamic queries run on the SELECT-only login in a host read transaction.

- `per=`: look up `(counter, key_value)` with no lock — mappings are immutable, so a hit is safe to render. On a miss, `assign_counter(sequence, counter, key_value)` takes a per-key `pg_advisory_xact_lock`, looks again, and returns the existing mapping or allocates from the `''` allocator and inserts the key row with that value. Two concurrent misses for one key allocate once, so `per=` has no gaps. The first line of a batch pays the allocator lock; every later line pays only its own counter (owner ruling 2026-10-23).

- Name-order locking within one call means two patterns on one sequence cannot deadlock each other. Two operations that insert into two models in opposite order can still deadlock on two sequences; Postgres detects it and one retries. The plugin guarantees no more than that.

- `sequences`: name plus default pattern. Env apply creates the `number_sequence` row when absent and never overwrites an existing pattern; after that the admin owns the pattern. A sequence is independent of the records: it needs no model field and no declared caller, and its keys need not be fields of any model (owner ruling 2026-10-24).

- Every sequence a package declares is callable from any of its commands (`sequences::<name>::next` and `peek`). No build refusal depends on whether a field or a command uses it.

## Record history

Record history stamps who created a row, who last changed it, and when.
A relation that keeps a log also has a history table, and a log trigger writes an entry to it for each row change.
[Naming](naming.md#reserved-names) reserves the four stamp column names, the platform principal names, and the `_history` suffix.

### Platform fixtures

The system fields and system tables of record history are platform fixtures, not application schema.
They are the four stamp columns, the `wamn_record_history_stamp` and `wamn_record_history_log` triggers, and each `<relation>_history` table.
Each fixture has one definition in [`deploy/sql`](../../deploy/sql).
The applier installs a fixture by name, and every other component recognizes it by name.
No component models a fixture, introspects it as a declaration, or projects it into the schema description.
The compiler generates no grant contribution for fixture or application fields.
Verification of an installed fixture is a string comparison against `pg_catalog`, not a typed round trip.

### Declaration

Every relation-owning model declares `audit_log`:

```json
"audit_log": {
  "columns": ["created_at", "created_by", "updated_at", "updated_by"],
  "retention": "none"
}
```

`columns` selects some of the four reserved names, and `[]` turns stamping off.
`retention` is `"none"`, `"unlimited"`, or `"P<n>D"`.
`"P<n>D"` keeps entries for n whole days, and n is a positive integer with no leading zero.
`"none"` keeps no log.
`columns` and `retention` are independent, so a relation with `"columns": []` can keep a log.
An overlay model inherits the declaration of the relation owner and does not declare its own.

A 30-day log with no stamp columns:

```json
"audit_log": {
  "columns": [],
  "retention": "P30D"
}
```

The [manifest validation](../../crates/catalog/src/manifest.rs) refuses a missing key, a key on an overlay model, and a repeated name.
It also refuses an actor without its time: `created_by` requires `created_at`, and `updated_by` requires `updated_at`.
It refuses every other retention, including `P0D`, weeks, months, years, time parts, fractions, and signs.
The [retention task](#retention-task) removes expired entries.

[Generation validation](../../crates/codegen/src/generate/validation.rs) compares the declaration with the schema.
It refuses a selected column that is absent or nullable, and a logged relation with no primary key.
A selected time column must be `timestamptz`, and a selected actor column must be `uuid`, the type of `platform."user".id`.
Generation also refuses a column with a reserved name that the declaration does not select.
Generation makes each column with a reserved stamp name server-owned by its name.
It therefore refuses a writable declaration of that column and omits it from generated input.
A stamp column needs no default, because the trigger sets every selected value.

### Stamp trigger

[`deploy/sql/record-history.sql`](../../deploy/sql/record-history.sql) creates schema `wamn_history` and the trigger function `wamn_history.stamp_row`.
The `CATALOG_SCHEMA_SQL` composition carries the file, and the file applies again without error.
The function reads the actor from `wamn_authority.current_principal_id()` and the time from `transaction_timestamp()`.
Every stamp in one transaction carries the same instant, and that instant is not the commit time.

- An insert sets every selected column.
- An update keeps the created pair.
- If a column other than the selected stamps changes, an update sets the updated pair. A true no-op keeps every stamp.
- The function replaces any value that a statement supplies for a selected column.
- A delete gets no stamp.
- A write with no bound actor raises SQLSTATE `55000` with the message `actor-required`, for every column selection.

In a project database, `created_by`, `updated_by`, and `deleted_by` reference `platform."user"(id)`.
In the system database, `created_by` and `updated_by` reference `identity.principal(id)`.
Both sets of foreign keys use `ON DELETE RESTRICT` and apply to the principal tables themselves.
PostgreSQL refuses a stamped write if the bound actor has no principal row in that database.
Each `<relation>_history` table records `changed_by` without a foreign key.
The platform trigger functions read `wamn_authority.current_principal_id()`.
Generated statements read it too: a create fills each actor field, an update fills the `updated_by` actor field, and a tombstone delete sets `deleted_by`.
`wamn_history.log_row_change` reads `(wamn_authority.current_identity()).operation` to record attribution.

The compiler emits each selected stamp function and trigger in an immutable migration under `history/`.
The trigger runs before each inserted or updated row and calls `wamn_history.<schema>__<relation>_stamp()`.
The compiler reads columns from its verification database and writes the function once for that migration version.
A later column or stamp declaration change appends another migration.
That migration replaces the selected functions and removes triggers that the declaration no longer needs.
SQLx executes authored and generated migrations in one version sequence under the restricted migration login.
Apply does not read or compare installed trigger text and does not repair drift on replay.
The catalog reader reads the relations selected by the compiler.

### History tables and the log trigger

Each relation whose retention is not `"none"` keeps a log in its own history table.
The history table is `<relation>_history` in the schema of the relation.
`wamn_history.create_history_table` in `record-history.sql` is the one definition of the table shape.
A package relation gets no `project_id` column.
`wamn_history.log_row_change` is the `AFTER INSERT OR UPDATE OR DELETE` row trigger function that writes one entry for each row change.
It writes the entry in the same transaction as the change.
It writes with the authority of the writer, so the `current_user` project base grants also governs the entry.

An entry has these columns:

- `position`: the per-row position, a `bigint` identity value that the function allocates under the row lock. Positions rise for each row, and gaps are allowed.
- `id` identifies the entry. PostgreSQL generates it with `uuidv7()`. A table that shows these entries uses it as the row key.
- `project_id`: the project of the row, only in a legacy history table under a project base grants.
- `row_key`: a JSONB object of the primary key columns.
- `type`: `insert`, `update`, or `delete`.
- `operation`: the source of the write, from `(wamn_authority.current_identity()).operation`.
- `changed_by`: the actor, from `wamn_authority.current_principal_id()`.
- `changed_at`: the one time of the entry, from `transaction_timestamp()`. Retention expires entries by this time.
- `transaction_id`: the 64-bit value of `pg_current_xact_id()`, stored as `bigint`.
- `before` and `after`: the JSONB images. A package relation keeps the `to_jsonb` spelling, and a platform relation keeps the spelling of `wamn_history.row_image`.

Every column is `NOT NULL`, and the primary key is `(row_key, position)`.
A CHECK on `operation` accepts three shapes only: an operation token, `wamn:<component>`, and `admin:<kebab-purpose>`.
The CHECK matches each shape by its grammar pattern.
The platform binding owns the closed component list, so a new component needs no change to a history table.

The function refuses a write that it cannot log:

- A write with no bound `wamn_authority.current_principal_id()` raises SQLSTATE `55000` with the message `actor-required`, as the stamp function does.
- A write with no bound `(wamn_authority.current_identity()).operation` raises SQLSTATE `55000` with the message `operation-required`.
- A write to a relation with no primary key raises SQLSTATE `55000` with the message `history-key-required`.

Entry contents:

- An insert records the complete resulting row, including defaults, in `after`, and its `before` is `{}`. That row is the starting state for reconstruction.
- An update records the prior and resulting values of the changed columns, including changes to the stamps and the revision column.
- A delete records the full row in `before`, and its `after` is `{}`.
- An update that changes a primary key column writes a delete entry under the old key and an insert entry under the new key. The shared transaction id links the two entries.
- On a shared relation, the trigger reads `OLD` and `NEW`, which hold the effective base and overlay row. An overlay change therefore captures the complete row without a change to the public input or result of the operation.
- An overlay change to a base relation writes to the history table of that relation, and the overlay declares nothing.
- Every entry records an actor and an operation. The `columns` selection controls row metadata only, not log contents.
- The per-row position orders entries. The transaction timestamp does not order concurrent changes and repeats within one transaction.
- A rolled-back change leaves no entry. A failure while the function writes the entry rolls back the change. An idempotent replay that returns the original result appends nothing.

The event envelope `txid` holds the low 32 bits of the entry transaction id.
The join from an event to its entries is therefore exact within one transaction id epoch.
Causation stays on the event, and the entry does not record it.

`wamn_history.row_image(record)` renders both images of an entry and the current row of a [history read](#history-read).
It sets `TimeZone` to UTC inside the function.
It spells each `timestamptz` column as the platform canonicalizer spells it: UTC RFC 3339 with exactly six fractional digits and a `Z`.
Every other value keeps the `to_jsonb` spelling.
The log function and the stamp function compare row values as JSONB text, so a change of numeric scale alone is a change.
The generated functions of a package relation compare each column as text, with the same result.

`platform.credential_history` keeps credential references and versions with unlimited retention.
Among the project runtime logins, only the platform login can read it, as with `platform.pat_history`.
Their images keep the `to_jsonb` spelling, so a `timestamptz` value carries the session offset.
Earlier entries can hold the canonical spelling, and the [history read](#history-read) canonicalizes both.
A primary key column of type `timestamptz` keeps the canonical spelling in `row_key`, so every entry of one row has one key.
Such a change moves the stamps and writes an entry. A true no-op moves no stamp and writes no entry.

The log function calls `row_image` with the authority of the writer.
`record-history.sql` therefore grants `USAGE` on `wamn_history` and `EXECUTE` on `row_image` and `timestamptz_image` to `wamn_db_owner`.
Package provisioning grants the same history privileges and schema `CREATE` to the restricted migration login, which owns its generated functions.
[`deploy/sql/record-history-app-grants.sql`](../../deploy/sql/record-history-app-grants.sql) grants the same three privileges to `wamn_app`.
`CATALOG_SCHEMA_SQL` composes it after `record-history.sql`.
Project initialization installs these shared helpers and grants before package migrations run.
Package apply uses the installed helpers.
The system database never applies it, so the system database has no `wamn_app` grant.

Generation refuses these declarations:

- A model table, an internal relation table or key, or a custom operation relation whose name ends with `_history`. A custom operation can read a history table, but it cannot declare an insert, an update, or a row lock on one.
- A logged relation whose longest derived history object name has 64 bytes or more. The longest name is `<relation>_history_transaction_id_not_null`, so the name of a logged relation has 31 bytes or fewer. The refusal names the relation.
- A logged relation with no primary key. Each entry keys the row by its primary key columns.

No generated `update` or `delete` exists over a history table, so no application operation can alter an entry.

The generated history migration creates each logged relation’s history table under the restricted migration login.
Generated history changes retain existing history tables and entries.
It records the CDC exclusion of each history table in `wamn_cdc_exclusion`, as it records an internal relation.
The exclusion row names the package that owns the relation, and its relation id is the history table name.

The generated migration installs one `wamn_record_history_log` trigger on each owned logged relation.
The trigger runs `AFTER INSERT OR UPDATE OR DELETE` for each row and executes the generated function `wamn_history.<schema>__<relation>_log()` with one argument, the retention.
The function names the primary key columns, every column of the relation, and the history table as static SQL, so a write reads no catalog and plans no dynamic statement.
It ignores the argument, which the retention run reads. A platform relation runs `wamn_history.log_row_change` with the same argument.
A retention of `"none"` removes the trigger, and the history table and its entries stay.
A retention change produces a new generated migration that replaces the log trigger.
Development and deployment execute the same immutable migration files.

The catalog reader skips every relation whose name ends with `_history`.
It reads none of its columns, constraints, indexes, sequences, triggers, rules, or policies.
The schema state id therefore stays the same when a relation starts or stops logging.

The generator recognizes the history table of each logged model by its name, and it adds no history table to the catalog.
It takes the history columns from `HISTORY_COLUMNS` in the [`wamn-record-history`](../../apps/crates/record-history/src/lib.rs) crate.
Authored SQL analysis and the required schema contract use that column list.
A custom operation cannot require or map a constraint of a history table.
The compiler writes history DDL as immutable files under `history/`.
Authored `migrations/` and generated `history/` share SQLx versions and checksums.
Each generated migration records the authored versions it follows.
An authored version change appends a history checkpoint even when its trigger definitions stay the same.
The compiler uses these immutable source checkpoints and committed migrations to refuse insertions below an existing version.
Publication also compares the sequence with earlier package artifacts.
Platform initialization installs the shared helpers from `deploy/sql/record-history.sql`.
Apply executes the emitted files through SQLx and records each successful version.
The changes statement reads entries at or after the cursor transaction.
One snapshot supplies xmin, xmax, and the visibility test.
It includes entries below xmin and visible entries below xmax.
Rows below xmin page first, and visible rows at or above xmin fill the remaining page space.
A page that carries any such row completes the pass and leaves its next cursor at xmin without an id.
`create_history_table` creates an index on `transaction_id` when the generated migration runs.
The log function is `SECURITY INVOKER`, so the writer needs that grant.
The reconciler reads the history table like any other package relation and keeps that grant.
The generation database creates the history tables before statement description, as [running tests](../operations/running-tests.md#application-generation-and-sqlx) describes.

### Retention task

A declared `"P<n>D"` retention is a minimum keep window.
It promises nothing about removal time, backups, holds, or erasure.
The retention task removes an expired entry on its next daily run, so its schedule sets the retention precision.

The [`record retention owner`](../../crates/env/src/prune_record_history.rs) runs the task.
It uses the project-specific audit retention login. Its shared role is `wamn_audit_retention`.
It refuses any login that is not an audit retention login for the derived environment project in the connected database.
The family is not a `wamn_platform` member, because no reader needs the edge.
`catalog-schema-prefix.sql` creates the stable role under the role bootstrap lock, beside `wamn_platform`.
The system database schema creates no audit retention role.

The verb reads the retention of each relation from the `wamn_record_history_log` trigger argument in `pg_trigger`.
It skips an `unlimited` relation.
Each relation runs in its own transaction, which binds `wamn:audit-retention` as the actor and the operation.
The transaction takes the audit retention advisory lock before it reads `pg_trigger`.
Package apply holds the same lock while SQLx runs generated history changes, so a retention change waits for a running delete.
The cutoff is `transaction_timestamp()` less n days, in UTC.
The verb deletes an entry older than the cutoff only when no earlier entry of the same row is at or after the cutoff.
It therefore removes a prefix of the history of a row, never an interior entry, and it writes no marker in the history table.
In the same statement, it raises the row of the history table in `wamn_history.pruning_watermark` to the highest transaction id that it removed.
The change feed reads that watermark to find an expired cursor.

apply-package owns the grants of the role.
It grants them in the transaction that reconciles the log triggers.
The role holds schema `USAGE`, `DELETE`, and `SELECT (row_key, position, changed_at)` on each history table whose log trigger carries `"P<n>D"`.
It also grants INSERT on `platform.tx_identity`, schema USAGE, and execution of the identity accessors.
It revokes every other privilege of the role. A change to `"unlimited"` or `"none"` removes that history table from its grants.
It changes nothing in a database that has no role.
The provisioning grant verifier reads `pg_trigger` in each database with the query that the verb runs.
It refuses any other grant and a grant on an `unlimited` history table.

### Integration state

The [integration base](../../apps/wamn_integration/README.md) owns `setting` and `log` in the `wamn_integration` schema.
Its private operations own their SQL and generated application grants.
An integration composes those operations and keeps domain records in the consumer application.
The [REST connector](../../apps/rest_connector/README.md) calls the consumer's registered `item.record` command through a pinned workflow dependency.

Its schedule uses the application principal and requires the consumer command permission.
Its event workflow reads consumer item inserts and records delivery outcomes in the base log.
Only the consumer schema requires CDC capture.

### Actors

The host inserts one caller row into `platform.tx_identity` immediately after `BEGIN`.
The primary key is `pg_current_xact_id()`. A trigger refuses another transaction id.
Application and dynamic query logins have INSERT only. The first insert fixes the caller until the transaction ends.
The SECURITY DEFINER function `wamn_authority.current_identity()` reads that transaction's row.
The row carries a required `principal_id`. It can name a user, a service, a platform component, or a workflow run's principal.
Its accessors expose the principal, role, and application. Policies call them through `(SELECT ...)` and refuse a missing identity.
A read operation and a dynamic query use REPEATABLE READ. After the insert, the host sets the transaction to READ ONLY.
The host keeps `search_path` and `statement_timeout` local to the transaction.
A shared map holds one pool per project and login.

The actor is the `platform."user"` id of the executing principal, never the credential.
The [execution page](execution.md#native-dispatch) lists the principal that the host binds for each type of delivery.
A writer outside the host inserts its caller into `platform.tx_identity` in its own transaction.
Migrations insert no identity row. Their platform login uses the protected `platform.login_principal` lookup.
The migration and build verification logins map to `ApplyPackage`. `wamn_db_owner` and the control owner `wamn_system` map to `Provisioning`.
An arbitrary installer login receives no fallback identity.
The platform owner owns this lookup. Application logins have no privileges on it.
Provisioning binds `wamn:provisioning`.
apply-package binds `wamn:apply-package` for package writes and operation grants.
The retention task binds `wamn:audit-retention`.
The identity row of a platform component also sets `operation` to the same `wamn:<component>` name.
Administrative SQL must bind the operator's user row, and test fixtures must bind a provisioned test principal.
Administrative SQL and test fixtures also bind `(wamn_authority.current_identity()).operation` as `admin:<kebab-purpose>`, including a transaction that only deletes rows.

`platform."user".type` is `user`, `service`, or `platform`, and it has no default.
Users have `user` rows, stations and integrations have `service` rows, and platform components have `platform` rows.
The type does not change how a principal authenticates.
A `platform` row carries its `wamn:<component>` name in `display_name` and its derived id.
Its email is `<component>@<platform-domain>`.
The `user_platform_principal_check` constraint pins each name and id pair, and it refuses a `wamn:` name on another type.
`wamn_app` has only `SELECT` on `platform."user"`.
The database is the org boundary, so `platform."user"` has no `project_id`, no row policy, and no project key index. Its key is `id`, and `email` is unique in the database.

The [platform principal owner](../../crates/env/src/env_fill.rs) renders the platform rows of a project database.
It refuses a platform domain that is not a valid domain name.
Its SQL binds `wamn:provisioning` first, so the `wamn:provisioning` row stamps itself.
The development environment, the verification world, and the Rust identity journey apply that SQL.

The [platform configuration writer](../../crates/env/src/configuration.rs) writes the platform configuration rows of one environment.
The writer runs on the environment's `wamn_administration` login, in one transaction that binds the caller and the operation, so each row write appends its history entry.
The writer keeps a row that already holds the given values, and it removes no row.

The stamped relations in [`deploy/sql/app-schema.sql`](../../deploy/sql/app-schema.sql) carry four stamp columns as `NOT NULL` and a `wamn_record_history_stamp` trigger.
The account relations are `user`, `role`, `user_role`, `permission`, `api_key`, and `env`.
The configuration relations are `file`, `number_sequence`, `number_counter`, and `setting`.
`env` holds at most one row. The host reads its boolean `active` flag. No row means active.
An integration selects a published type and authentication scheme for one project.
A connection holds that integration's configuration for one environment.
An external system identifies the external account that records come from.
Each relation except `number_counter` also has a `wamn_record_history_log` trigger with the retention `unlimited`, and a history table.
`number_counter` has no history table, because one entry per counter advance doubles the writes of every create.
The database separates environments. The platform account and configuration tables and their history tables have no `project_id`, row policy, or project key index.
`role` keys on `name`. `user_role` keys on `(user_id, role_name)`, and `permission` keys on `(role_name, permission)`.
`role.active` controls whether its assignments and permissions grant authority. Deactivation keeps both sets of rows.
Their foreign keys reference one column. `api_key` keys on `id`, and `key_hash` is unique in the database.
`env` uses a boolean `id` primary key constrained to `true`. Its default is `true`, so it holds at most one status row.
No status row means active. The application login reads that row from its selected environment database.
History keys contain no `project_id`. Environment history uses the key `{"id": true}`.
The system registry stores placement as separate `org`, `env`, and `project` columns.
The `env` column in `catalog.workflow` and `wamn_run.run` stores the short name, such as `dev`.
Target JSON, catalog identities, run keys, and manifest targets use `project_env_key`.
Event fields and workload identity use `project_env_key`. Credential hashes frame that name.
The management variable is `WAMN_MANAGEMENT_PROJECT_ENV_KEY`. The `ingress` component's workload configuration carries `wamn.project_env_key`.
The event subject keeps its separate organization, project, and short environment tokens.
Auth cache keys include the environment key, so separate environments keep separate cached facts.
`wamn_app` holds `USAGE` on `platform`, `SELECT` on `user`, `role`, `user_role`, `permission`, `env` and the seven platform configuration tables, `EXECUTE` on `platform.bump_counter`, `platform.assign_counter` and `platform.set_counter`, and the write log grants. It holds nothing else in `platform`: no grant on `api_key` or on a history table.
`platform.bump_counter(sequence, counter, key)` is `SECURITY DEFINER`. It inserts the counter row at 1 when the row is absent, returns the value, and increments it, under the row lock. It tests no project and reads no claim. It refuses an id that is not a sequence with `undefined_object`. Guest numbering SQL resolves the sequence by `wamn_authority.current_app()` and the sequence name.
The guest calls the counter functions in the host operation transaction.
Dynamic queries use the SELECT-only login and cannot call these write functions.
`platform.assign_counter(sequence, counter, key)` is `SECURITY DEFINER` and makes sure of the sequence id in the same way. It gives a `per=` counter one value for each key: under a transaction advisory lock on the key, it returns the value of the key row, or takes the next value of the `''` allocator row and inserts the key row with it. It refuses the `''` key with `invalid_parameter_value`.
`platform.set_counter(sequence, counter, key, value)` is `SECURITY DEFINER` and makes sure of the sequence id in the same way. It is the write of the `number_counter.set` host route: under the row lock, it inserts the counter row with the value or sets the value of the row. It refuses a value below 1 with `invalid_parameter_value`.
The administration family role `wamn_administration` holds `SELECT`, `INSERT`, `UPDATE`, and `DELETE` on `user`, `user_role`, `permission`, and `env`.
It holds the same grants on `external_system`, `integration`, `connection`, `file`, `number_sequence`, and `setting`.
It holds no grant on `number_counter`: only `platform.bump_counter`, `platform.assign_counter` and `platform.set_counter` write it.
It holds `INSERT` on the entry columns of their eight history tables, `USAGE` on `wamn_history`, and `EXECUTE` on `wamn_history.row_image`.
The `external_system`, `integration`, and `connection` projections have no history tables.
No entry column names a project, and administration holds no project derivation grant.
It holds `USAGE` on `catalog` and `SELECT` on `catalog.releases`.
Role commands use the application host's `wamn_platform` grants of `SELECT`, `INSERT`, and `UPDATE` on `role`. The next authorization read sees changes to role activity.
Identity password login reads active org membership in the system database and needs no project role reader.
The audit retention role holds no grant on these history tables, because their retention is `unlimited`.
Foreign keys refuse deletion of a referenced user or role. Explicit grant revocations record the actor and operation in history.
The log copies full rows, including `api_key.key_hash`.
A column that is secret at rest does not belong in a stamped relation.
Project initialization installs `record-history.sql` and then `record-history-app-grants.sql` before `app-schema.sql`.
`platform.write_log` is the one exception: it has no stamps and no trigger.
It is the idempotency record, and the rows that the work writes carry the actor ([app-schema.sql](../../deploy/sql/app-schema.sql#L412)).

The run plane stamps `run_queue`.
The three effect tables still have no production append writer.
Their stamps apply to administrative writes and future writers that bind an actor.

### Catalog stamps

The project catalog stamps `catalog.package` rows and keeps their row history.
`catalog.connection_requirement` stores each package's declared names, interfaces, and modes and keeps row history.
The project database owns immutable `platform.connection_generation` rows with parameters and credential references.
Package application binds `wamn:apply-package` for migrations and catalog writes.
Environment staging, connection administration, local development bindings, and minimum recording bind `wamn:provisioning`, as the platform configuration projection does.
`platform.connection` and `catalog.workflow` keep their existing metadata and have record history triggers.

### Files

`platform.file` records one owning application and the connection generation that stored its bytes.
Application tables can reference `platform.file(id)`, `platform.external_system(id)`, and `platform."user"(id)`.
Connection deactivation preserves these references. A foreign key refuses deletion of a referenced file.
Application roles read file metadata but cannot insert, update, or delete it.
File rows use the standard stamps and unlimited history.

The package declares its store binding. `env.yaml` binds that declaration to an immutable connection name.

The registry owns application bindings. Release hosts receive no binding map in their target.
Calls that name a binding require its registry row for the org, project, environment, application, and alias.
The host also requires a component in the application's packages to declare that blobstore alias.
Binding changes do not restart release hosts.

C4 covers GCS and S3. C10 owns disk stores and eviction.
Each mutation requires a write binding. Native host code transfers bytes, and guest operations carry only `file_id`.
No file byte transfer changes WIT.

Uploads stream to `<env>/_wamn_files/staging/<uuid>` under the binding prefix.
The host commits metadata, copies staging to `<env>/_wamn_files/live/<uuid>`, and deletes staging.
Reads repair a missing live object from staging.
The host collector reconciles staged objects before applying the one-day age rule to live objects.
It reads exact file keys through its application login and promotes staged bytes when their metadata row exists.
It removes staged bytes without a row after the 30-second invocation limit plus a 60-second margin.
The collector matches connection identities to the same physical store before reconciliation.
Each storage request uses the client timeout. The scan has no overall deadline.
The bucket lifecycle rule aborts incomplete multipart uploads after one day.
Unlinked metadata and live objects never expire by age alone.
Raw blobstore writes, deletes, and clears refuse file-managed keys and their public copies.

The app HTTP Service carries file transfers.
Web translates `/<project>/<app>/api/files` and its child paths to the host path `/api/<app>/files`.
Web streams upload bodies to the Service.
The storage layer still refuses sizes outside the metadata integer range.

File transfers share the route authenticator and its authentication cache for sessions and PATs.
Every file route requires its operation grant.
The application URL requires a session with `file.get` on the owning application.
Anonymous callers receive 401. A caller without the grant receives 403.
Private files return 403 through that URL, including for administrators.
Another application never serves the file.

Reads by `file_id` use the recorded connection's active generation.
Removing a binding preserves these reads and application references to the file.
Deactivating the connection refuses new reads and writes. The database also checks that new file rows use an active store.

A package marks a UUID result field with `result.signed_reads` in its public KCL operation declaration. Each entry may set `lifetime_seconds`; omission selects 900 seconds. The compiler refuses zero and values above 900.
The host replaces that file ID with a signed URL after the operation returns. The guest uses the existing WIT contract.
The roles that hold the operation can read the private file through that result.
The optional `lifetime_seconds` accepts 1 through 900 and defaults to 900. Signed URLs last at most 15 minutes.
GCS uses IAM `signBlob` with the pod identity and stores no signing key.
S3 reads its credential through `wamn_kubernetes::Store`. Kubernetes Secrets hold the values. Each write names the environment coordinate. The database accepts only `k8s` references.
Reads and deletes use the bucket and prefix of the recorded generation.

Public exposure requires the optional `cdn_host` store parameter, without a descriptor version change.
The host copies bytes to `<env>/public/_wamn_files/live/<uuid>` under the binding prefix and stores `url`.
Public copies carry `Cache-Control: max-age=3600`.
Unexpose deletes the origin object at once and clears the URL, without a cache purge.
Expose and unexpose are idempotent.

If an object delete fails after the row deletion commits, the host logs the object key and does not retry.
Collector follow-up belongs to `wamn-2wdsf.4`.

The full schema files own the platform schemas and build fresh installations.

- `file` is the only file table. An image is a file with an image media type; `width` and `height` are nullable. `connection_id` names the store. Each row pins its app and connection. Reads and deletes use the active generation's bucket and prefix. The application links `file_id` from its own table (which record, which purpose). No generic attachment-by-(table, id) table.

- Storing is two short calls: `file.put(binding, bytes)` streams the bytes to the store the binding names, inserts the row in its own commit and returns `file_id`; the application operation then carries `file_id` like any reference. No transaction waits on the store. A store is a connection with a store integration (`s3` or `gcs`), declared by the package and bound by name in `env.yaml` with `mode = write`.

- `exposure` is per file: `app` (default; the session holds `file.get` on the owning application, at `/<project>/<app>/api/files/<id>`), `private` (only an operation that returns a short-lived signed url; so the roles holding that operation), `public` (anyone with the link, no login). `url` is stored only for `public`, so old links survive a CDN change. Another application never serves the row.

### System database

The system PostgreSQL connection budget is fixed at 320. Each endpoint uses one PgBouncer pod. The caps for connections to `wamn_system` default to 50 for control transactions, 80 for worker sessions, and 20 for worker transactions. The chart keeps their combined cap at or below 150. Each endpoint can also open up to 20 connections to `postgres` for password lookup.

PgBouncer queues clients until it can assign a server connection or the login or query times out. An unused connection closes after five seconds so another login can use that slot. The chart defaults to a 120-second wait for control and 900 seconds for workers. A client can set a shorter deadline.

Identity connects directly with its certificate. Each replica can use eight pooled connections for password routes and event writes, and eight direct connections for workload routes. An invitation holds its workload slot until its delivery writes finish, even if the HTTP request times out. Each replica also keeps one dedicated connection for JWKS and health, and can open one maintenance connection for rotation or pruning. The fixed budget leaves room for identity during rollout, install Jobs, CNPG, and reserved PostgreSQL connections.

These system database paths pin a backend across statements or transactions.

| File and symbol | Session state |
| --- | --- |
| `crates/env/src/registry/lifecycle_lock.rs` — `LifecycleLock::acquire_env`, `acquire_wait`, `start` | Session advisory lock and `idle_session_timeout` across worker lifecycle operations. The worker opens this connection in `crates/env/src/env_sql_effects.rs::lock_env`. |
| `crates/platform-install/src/platform_database.rs` — `lock_org_login` | The org SQL Job holds a session advisory lock across role changes and Secret writes in `provision_org::provision`. |
| `crates/postgres/src/migrations.rs` — `apply_target` | The system migration login holds a session advisory lock across migration checks and apply. Entry point `crates/platform-install/src/provision_system.rs::initialize_system`. |
| `crates/identity/src/identity/session_keys.rs` — `rotate_session_keys` | Direct maintenance session serializes scheduled signing-key rotation with a session advisory lock. |
| `crates/identity/src/identity/nats_store.rs` — `ensure_env` | E5.7 uses the pinned workload connection for the per-env account advisory lock, including publication after commit. |

Control's serialized writer, the worker's registry reads, its final settings write, and its outcome journal use transaction poolers. Transaction-local settings and transaction advisory locks stay within the owning transaction. The install Job runs bootstrap and password lookup setup using its direct admin certificate.

A connection write in control checks the env lock with a transaction advisory lock inside its authorization transaction. It holds no lock after that transaction ends, so a worker operation that starts during a connection write does not wait for it.

The worker lifecycle lock callers under `crates/env/src/env/` are `lifecycle.rs::configure`, `delete.rs::deactivate`, operations without a companion Job in `operation.rs::app`, `operation_phase.rs::Phase::serve`, and the schema branch of `worker.rs::execute_task`. For paired operations, the env Job owns the lock and the project Job uses the transaction Pooler for system SQL.

The vendored CloudNativePG chart 0.29.2 exposes the Pooler mode and PgBouncer parameters. Its operator 1.30.2 defaults to PgBouncer 1.26.1. The transaction endpoints track named prepared statements so SQLx 0.9.0 can use them across server connections (`sqlx-postgres/src/connection/executor.rs`). [CloudNativePG Pooler options](https://github.com/cloudnative-pg/cloudnative-pg/blob/v1.30.2/docs/src/connection_pooling.md), [operator image defaults](https://github.com/cloudnative-pg/cloudnative-pg/blob/v1.30.2/pkg/versions/versions.go), [PgBouncer 1.26.1 parameters](https://github.com/pgbouncer/pgbouncer/blob/pgbouncer_1_26_1/doc/config.md)

The system database owns the integration catalog, `registry.integration_type` and `registry.integration_type_version`.
It also owns `registry.target`, the deployment target identities.
The full system schema files install these tables.
The catalog seeds `http`, `gcs`, and `s3`, each with `runtime_type = host` and `exclusive = false`.
The target table stores `id`, unique `name`, `type` (`local` or `cloud`), `active`, and nullable `last_seen_at`.
It seeds one active target named `cloud`, with no release time. Repeated schema upgrades create no additional seeds.
These catalog and target tables exist only in the system database and grant no application access.
An environment stores its target identity on first apply. The target cannot change. `target_application` and the target platform connection remain separate work.
Provisioning records the unique Kubernetes namespace in `registry.env.namespace`.
It creates the env worker login and initializes the budgets and container defaults in `registry.env_quota` in the same transaction.
On kind, a Job in `platform` commits these rows and publishes the worker login to its assigned Secret.
The operator command reads the public quota from the Job result and applies the remaining Kubernetes objects.
`registry.login_org()` and `registry.login_env()` resolve the worker's coordinates from its authenticated login.
Row policies restrict environment data to that worker's environment. Control still spans its org's environments.
Only provisioning can add a mapping. Environment apply requires an existing mapping.
Identity uses this mapping after Kubernetes TokenReview to authorize NATS credentials.
It records project user public keys in `identity.nats_user` so it can revoke them after deactivation.
Account publication runs after its database transaction commits.

The system database (`wamn_system`) stamps its identity authority relations.
These relations are `identity.principal`, `identity.org_membership`, `identity.org_role`, `identity.project_role`, and `identity.project_env_membership`.
Each relation carries the four stamp columns as `NOT NULL` with no default, and a static `wamn_record_history_stamp` trigger.
The full system schema also stamps `registry.meta`, `registry.org`, `registry.env`, `registry.env_quota`, `registry.project`, `registry.project_env`, and `registry.capture_gap`.
It stamps `identity.session_key`, `identity.session_signing_state`, and `identity.password_attempt` too.
The full control schema stamps registry declarations and `wamn_authority.author_login_projects`.
The system operations tables carry no stamps. The append-only `provisioning.platform_event` journal records each lifecycle event with its own timestamp, caller, and command ID.
In the system database, the actor is an `identity.principal` id.
Registry rows, including app connection bindings, keep unlimited history.
Foreign keys restrict parent deletion where the product has no row-delete path.
Password login expiry can delete renewal credentials by cascade.
Project reactivation explicitly deletes capture gaps before deleting the old reader registration. The foreign key from a gap to its reader allows a cascade.
The system logs changes to the identity authority relations listed above and to `identity.password_credential`.
History keeps the actor, operation, and row changes. A control route binds its sealed operation id.

The `SYSTEM_SCHEMA_SQL` composition in [platform installation](../../crates/platform-install/src/lib.rs) installs `record-history.sql` before [`deploy/sql/system-schema.sql`](../../deploy/sql/system-schema.sql).
Initialization creates the `NOLOGIN` owner roles before installing these helpers.
A separate managed migration login inherits the selected owner role and runs the platform migration sequence.
`SYSTEM_SCHEMA_SQL` does not carry `record-history-app-grants.sql`.

`identity.principal.type` is `user` or `platform`.
A `platform` row carries its `wamn:<component>` name in `subject` and in `display_name`, and its derived id.
The `principal_platform_principal_check` constraint pins that subject, display name, and id.
It also refuses a `wamn:` display name on another type, and the subject pattern of another type refuses a colon.
The schema seeds `wamn:provisioning`, `wamn:identity-service`, and `wamn:apply-package` under the provisioning principal.
A platform principal cannot authenticate.
The system identity issuer binds `wamn:identity-service` for service writes.
Control binds the calling administrator when it writes a project service row or a PAT.

Project service principals are `platform."user"` rows with type `service` and issuer `wamn`.
Their subject identifies the service. Their email uses that subject and `registry.meta.platform_domain`.
Project PATs live in `platform.pat` and reference the local service principal.
The platform login can select, insert, and update PAT rows. Guest SQL cannot read PAT rows or their history.
PATs, connections, connection generations, external systems, packages, connection requirements, and workflows keep unlimited row history.

### History read

A history read is an ordinary public custom projection with its own operation token and grant.
Its authored fields decide which prior data it shows.
The log carries copied business values, so a grant of a history read is a new read surface.
The `receiving.load_purchase_order_history` operation of [Receiving](../../apps/wamn_receiving/wamn.k) shows the pattern.

The read is one flat `bounded_list` over the history table of one relation:

- Typed key inputs build `row_key` with `jsonb_build_object`, because the client refuses a JSON input.
- The inputs `after_position` and `limit` select one page in ascending position order.
- An authored `LIMIT` caps the `limit` input.
- Each result row carries one entry, the current row image, and the head position of the row. No field is nullable.
- `before`, `after`, and the current row are text fields that hold JSONB text, so the host and the client keep their spelling.
- The current row comes from `wamn_history.row_image` with the alias of the relation, or from the declared columns on a relation that an overlay extends. A deleted row has the current image `{}`.
- A row with no retained entries returns an empty page.

An overlay can add columns to a shared relation, and the images of the log carry them.
A history read on such a relation therefore shows only the columns that it declares:

- Its SQL builds the current row with `jsonb_build_object` from the declared columns, so the read needs no grant on an overlay column.
- `wamn_history.timestamptz_image` spells each `timestamptz` column as `wamn_history.row_image` spells it. `record-history.sql` grants `EXECUTE` on it to `wamn_db_owner`, and `record-history-app-grants.sql` grants it to `wamn_app`.
- The guest keeps only the declared columns of `before`, `after`, and the current row with `retain_columns` from `wamn-record-history`. Each kept member keeps its raw text, except a `timestamptz` column that the generated `TIMESTAMPTZ_COLUMNS` of the model names. That value takes the canonical spelling from either spelling.

[Receiving](../../apps/wamn_receiving/query/load_purchase_order_history.sql) reads `purchase_order` this way, and its read shows no Acme column.
An overlay history read uses the same rule with its own columns.

The compiler uses `pg_query` to read PostgreSQL syntax.
A whole-row reference reads every column of its relation.

The [`wamn-record-history`](../../apps/crates/record-history/src/lib.rs) crate holds the one fold, and both workspaces register it for guests, the client, and tests.
`state_at` takes every row of every page and returns `Present`, `Absent`, or `Unavailable` at a per-row position.
It folds backward from the current row, or from the `before` image of a final delete.
It keeps each column value as raw JSON text and replaces whole values, so numeric scale and every other spelling survive.
Every position before the oldest retained entry is unavailable.
The fold refuses rows with different head positions, positions that do not rise, and a read that ends before the head position.

The guarantee is bounded historical state:

- If a complete chain and a starting state remain, the fold reconstructs the state at a retained per-row position.
- A live row whose insert entry expired still reconstructs across its retained diffs.
- After the `before` image of a deleted row expires, the contents of that row are unavailable.
- If the oldest retained entry of a row is its insert, the history of that row is complete. Otherwise, the history of that row is incomplete.
- No wall-clock "as of" read exists, because transaction timestamps do not order concurrent changes.
- An intermediate state inside one transaction was never visible to another caller.

### Limits

Stamps and log entries are correct for writes through the supported platform paths.
On those paths, the triggers exist and every writer binds its executing principal and its operation.
`wamn env apply` applies `app-schema.sql` to the project database and writes its platform rows.
The release stage also creates one service principal for each application with a scheduled workflow, targeted to that environment.
The stage writes the service row and its dependency grants in the project database.
It reads the platform domain from `registry.meta.platform_domain`, and it refuses while that value is unset.
It creates the `platform.number_sequence` row of each sequence that the packages declare, as [Numbering](#numbering) describes.
It writes or reactivates a user row for each eligible user with project environment membership or inherited administration.
When the user loses access to that project environment, projection keeps the row for stamps, disables it, revokes its PATs, and removes its role assignments.
`project_authority` uses `identity.is_project_admin` to set or remove the user's `admin` assignment in `platform.user_role`.
The identity owner creates that user in `identity.principal`.
One email address names one principal for the whole platform.
A user who works in two organizations holds one principal and two memberships.
A user row carries the email of that user from `identity.principal`.
When an admin grant changes, control runs the same projection with the administration login bound to the caller and the route's sealed operation id.
Control also runs the projection periodically under the provisioning identity.
The application host writes roles, permissions and user roles through its [host routes](execution.md#host-run-routes) with the same login and the same binding.
The bootstrap invitation writes system membership. The environment lifecycle projects it when the application database is initialized.
A session requires an active `platform."user"` row in the project environment.
The caller sees `permission-denied`.
The host reads the user row and active roles when it resolves the session's grants. [Auth memory](execution.md#auth-memory)
Application SQL cannot replace the host caller. A second identity insert fails, and application logins cannot update or delete identity rows.
Administrative SQL still controls its own attribution.

A very large `"P<n>D"` day count stops the retention verb at that relation, and the verb prunes no later relation of that database.

The compiler checks statement value shapes against the migrated build database.
Runtime privileges remain the database's responsibility.

The history read has two more limits:

- The fold does not compare the current row with the newest entry. It cannot see a change that the log did not record, such as a change while the retention was `"none"`.
- The fold does not follow a column that a migration adds or drops between entries.

## Event capture

An environment release can hold applications whose models use different schemas.
Apply resolves each event registration through its `source_package` and model key `entity`.
It selects only the schemas of those source models, for both workflow and handler registrations.

CDC is change data capture.
No registration means no CDC setup.
One registered schema enables capture of that schema.
Two registered schemas refuse with `one environment captures one schema`.
A schema whose models have no registration is not captured.

## Model versions

A model version uses PostgreSQL's current WAL position, the position in its write-ahead log.
The host reads `pg_current_wal_lsn()::text` before it opens the query snapshot.
It uses that position for every declared relation in the weak ETag, together with the release digest and relation names.
Committed writes from every host advance the WAL position without a counter row or a table-level lock.
Unrelated writes and rolled-back work can also advance it, so they can invalidate a tag without a change to the queried rows.
The position belongs to the database server, not to one relation.

An admitted read-only call emits no causation message, so it does not invalidate its own tag.
The read uses the callable-HTTP connection and needs no application-table grant.
The list reads this position before it runs the query, as [execution](execution.md) describes.
A failed position read leaves the response without an ETag.
Fresh databases install none of these objects. The compiler emits record history triggers as immutable migrations.

## Canonical values and SQL names

`wamn-digest` owns canonical JSON bytes and SHA-256 identities.
`wamn-scalar` owns number and timestamp text formats and the SQL type enum.
Scalar formats serve SQL input and cursor parsing. Request hashes preserve the supplied spelling.
A generated update compares each supplied field with its current value as PostgreSQL text.
A numeric scale-only change, such as `1.0` to `1.00`, is therefore a change that increases the revision.

Keyset pagination uses `id` as the total-order tie-breaker in the primary sort direction.
Descending order reverses the compound order.
Cursor timestamps use UTC RFC 3339 with exactly six fractional digits.
Cursor numerics preserve their PostgreSQL scale.

Constraint and ordinary-index names follow this pattern unless an explicit shorter name is required:

```text
<table>_<column_1>[_<column_n>]_<type>
```

Columns appear in table-definition order.
Types are `pkey`, `key`, `fkey`, `check`, and `idx` for primary keys, unique constraints, foreign keys, SQL `CHECK` constraints, and ordinary indexes.
Names must contain fewer than 64 bytes.
The author supplies an explicit shorter name when needed. Tools do not silently abbreviate or accept PostgreSQL truncation.

For database preparation and SQLx commands, use the [operations pages](../operations/README.md).
Test database isolation has one definition in [running tests](../operations/running-tests.md#test-database-isolation).

### Project integrations and credentials

Connection readers belong to a project deployment, not to the process.
The invocation record in `wamn-connection` selects that reader and its immutable loaded release.
The host refuses a project or digest mismatch before it resolves a connection binding.
Credential generations and revocation still apply to every call and open blob handle.
Several loaded releases of one project share its reader, while each release retains its own binding facts.

The control role keeps its existing table grants. Connection administration uses `registry.configure_connection` and the targeted `registry.connection_*` read functions.
These functions return only non-secret authority. The write function creates a service principal only with its connection and returns its id for `AuthDrops`.
The upgrade import reads retained bindings through `catalog.connection_upgrade_bindings(text,text)`, without reading the catalog tables.
Catalog bootstrap installs this function after its tables. Application schema installation does not require the catalog schema.
Provisioning grants execution to `wamn_administration`.
The database owner owns each `SECURITY DEFINER` function: `wamn_system` in the system database and `wamn_db_owner` in a project database.
Each function pins `search_path` to `pg_catalog`.
PUBLIC holds no execute grant. Only the control or administration role receives the execute grant that it needs.
Control logins can read hierarchy rows and write their declared identity and lifecycle fields. Postgres row security limits these operations to the authenticated login’s org. Its control policy helpers grant execution to each role with access to the protected relations and grant none to `PUBLIC`. Connection writes still use the restricted functions.

### Application connection bindings

Environment apply reads connection projections through targeted system functions.
They do not add table grants to the control or administration roles.

### Record provenance

An imported application record carries `external_system_id` and `external_id`.
The first column references `platform.external_system.id`. The pair has a unique constraint.
These columns identify the source system and its record, independently of the connection that imported it.
The REST consumer fixture records this pair alongside its local key and name.

Package verification supplies an empty relation with the public provenance key.
It reads no registry. Introspection permits references to the public keys of `platform.external_system`, `platform.file`, and `platform."user"`.
Package migration grants schema access and REFERENCES only while the owner creates this foreign key, then removes those temporary grants.

Database connection configuration contains no password. One native basic-auth Secret stores each role's username and password. SQLx resolves that Secret and the cluster CA in the login’s namespace. Operator connections also require verified TLS.

Applications may import `wamn:postgres/client@0.4.0` for dynamic SQL. The interface exposes only `query`. It has no write method, transaction resource or cursor resource. Each call uses a separate login that inherits `wamn_query`. This role has SELECT privileges and no application writer membership. Each dynamic call runs inside a read-only transaction. Operation SQL uses the separate host transaction on `wamn_app`. Both interfaces stream their rows and report completion separately.
