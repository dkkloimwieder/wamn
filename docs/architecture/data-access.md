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

Deployment sets one runtime schema for each SQL-bearing application in its workload configuration.
It derives the schema from the models, internal relations and declared SQL relations of the application and its composed bases.
An application can declare models that refer to base relations without defining model operations.
The base retains ownership of those tables.
A base is composed if a component of the application contains it. The build composes only a base that the component imports, so a pin in `base_dependencies` alone does not count.
Admission reads the component bytes and records the digests of the pinned bases in the published component descriptor. The bases of a composed base count too.
A package published before admission recorded these digests looks like a package without composed bases. Publish it again so that deployment can check its bases.
Deployment refuses a package whose SQL needs more than one schema, before it stops or changes anything. The error names the package, its composed bases and their schemas.
The host uses the configured schema for unqualified SQL in the application's transactions.

Package migrations run through SQLx under one restricted login for the project database.
PostgreSQL ownership and privileges govern their effects.
WAMN requires `wamn_migration` to own the project database before it runs package SQL.
It rejects a login with `SUPERUSER`, `CREATEDB`, `CREATEROLE`, `REPLICATION`, or `BYPASSRLS`.
Project setup revokes default `EXECUTE` access for `PUBLIC` on functions that the migration login creates.
The connection logs in directly as the migration role, so `RESET ROLE` keeps the same restricted identity.
Trusted catalog writes and grants use a separate connection.

Project setup uses a separate migration database connection on every environment apply.
An explicit SQL connection must use the restricted migration login and its own credentials.
The administrator connection prepares database privileges. It does not run package SQL.

The catalog reader reads tables and views.
Selected column types and generated properties must still fit the generated action.
A migration can opt out of a transaction with `-- no-transaction`.
Its SQL must support retries after partial execution.
PostgreSQL privileges restrict the schemas that the migration login can change.
The platform alone installs its declared extension list, `btree_gist` and `pg_stat_statements`, before application migration SQL.

Generated history migrations install record history triggers and tables.
The catalog reader skips them by name, as [record history](#record-history) describes.

Each project has its own CloudNativePG Cluster.
CloudNativePG creates the project database with `wamn_migration` as owner and installs extensions from the Database resource.
The worker connects as `wamn_migration` to apply pending project migrations and run shared SQL before package migrations.
The other logins are `wamn_app_login`, `wamn_platform_login`, and `wamn_cdc`.
The runtime logins inherit the existing group roles.
Project role provisioning sets default privileges on the package migration login.
Its new model tables grant SELECT, INSERT, UPDATE and DELETE to `wamn_app`.
Its new model sequences grant USAGE, SELECT and UPDATE to `wamn_app`.
The role can read model history tables. It has no access to their position sequences.
The platform owner creates model schemas. Package apply grants USAGE on each model schema to `wamn_app` and `wamn_platform`.
It grants USAGE and CREATE on that schema to the migration login. These grants do not apply to future platform schemas.
The separate catalog connection creates platform-owned relations. The table and sequence defaults do not cover those relations.
The worker prepares capture before model schemas exist. Each package adds its model tables after migration.

Each [device permission](../../deploy/sql/project/0005_connection_app.sql) in `platform.connection_app` pairs a connection UUID with an app name.
The project database stamps each change and records its history. The application database role has no access.
A grant can precede deployment. It also applies to a later app with the same name.

For each [edge call](edge.md#platform-connection), the host takes the project, environment and app from the invocation.
One query reads the connection, its state, service user, log settings and app permission. The host caches no permission.
It releases the database connection before sending the NATS request. The calling operation can still hold its own transaction.

The project database retains an immutable history in `platform.connection_event`.
The platform login can append events and read the history and its lookup tables.
Admins of the project environment read the history through `connection.events`.
An event contains connection and actor IDs, generation, time, a type code, and an outcome code.
The actor ID references `platform."user"(id)`.

Each entity map records its relation OID, package, and entity.
The relation of a captured model has its row in `wamn_entity`, and the relation of an excluded model has its row in `wamn_cdc_exclusion`.
A row stays while its relation lives, also when its model leaves the manifest.
Package apply refuses rebinding an existing relation OID to another package or entity.
Before and after migrations, package apply refuses a captured model whose relation has an exclusion row, and an excluded model whose relation has an entity row.
Package apply also refuses a schema change of a relation that has a row in either map.
The project publication keeps a declared captured relation or a current member only when that relation has an entity row.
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

Every package under `packages/` declares its manifest in `wamn.k`, a KCL file.
`wamn build` refuses an authored `wamn.json` beside `wamn.k`.
Test fixtures outside `packages/` keep a hand-written `wamn.json`.
`wamn build` compiles `wamn.k` to `wamn.json` in the package build output. All readers use this file.
The author states a fact once, in the place that owns it.
The schema module and generator fill authoring defaults. The generator adds each member that the table below marks as derived.
The schema module and generation refuse a derived member that `wamn.k` states.
An optional key without a default stays absent unless the author sets it. Set `connection` to `None` to omit it. The generator fills request bounds even when the author sets them to `None`.

The following map covers the application manifest fields and their nested declarations.
A schema fact describes the database. A permission or writable-field list selects authority over that database.
The generator compares those choices with the schema and SQL. It does not replace them with broader inferred authority.

| Declaration | Authoritative source and treatment |
| --- | --- |
| `package.id`, `package.version` | WAMN package identity. Cargo names an artifact and does not determine this coordinate. Retain. |
| `models.*.schema`, `.table`, `.owner` | Application relation selection and package ownership. PostgreSQL supplies the selected relation's schema. Retain selection and ownership. |
| `models.*.default_sort.field`, `.direction` | Each model declares the default sort for its query. The compiler retains it on the model and uses it to generate the query contract. |
| `server_owned_fields` | The application selects fields that clients cannot write. Generation marks `created_at`, `created_by`, `updated_at` and `updated_by` as server-owned when the table has them. Generation refuses a list that names one of these columns. |
| `enum_fields` | The KCL model schema rejects this member in `wamn.k`. The compiler derives allowed text values from PostgreSQL constraints of the form `CHECK (column IN ('a', ...))`. If a parsed model carries a list for a column with a CHECK, the list can match or narrow the CHECK set. The generator refuses wider sets. |
| `min_lengths` | Application value policy: the fewest characters that a text column holds after a trim. The generated typed export refuses a shorter value with `invalid_input` on its field. The author writes `CHECK (char_length(btrim(<column>)) >= <n>)` in a migration, and generation refuses the model without it. That CHECK is the database guard and never the answer, so no operation contract lists it. Retain. |
| `audit_log.columns`, `.retention` | Application history policy. Retain. |
| `models.*.cdc` | The relation owner can set `excluded` to omit the table from [event capture](#event-capture). |
| `operations` keys, `permission`, `writable_fields`, `revision_field`, `result` | Application operation, authority, revision, and result choices. Retain. |
| Create `values` | Application value policy for a new record: the subset of an `enum_fields` list that a create accepts. The generated input contract states it, and states the model list for every other enum field, so a client and the generated route schema offer only those values. Retain. |
| CRUD `error_details` | Generator-owned error vocabulary and details, derived from operation type and applicable database constraints. Remove from authored input. |
| `authored_sql.default`, `.variants[].field`, `.direction`, `.path` | Application selection of SQL files for each supported query order. If the application supplies no SQL files, the compiler generates the query from the model and its filters, search, and sort. |
| `filters[].field`, `sort.fields`, `.directions` | Application query filters and available sort orders. |
| `filters[].match` | Application match mode of one filter. `exact` is the default and the contract leaves it unstated. `contains` and `prefix` match a part or the start of a text field with no `enum_fields` list. `range` takes one object with an optional inclusive `min` and `max`, on an int32, float64, numeric or timestamptz field. `is_null` takes one boolean on a nullable field: true keeps the empty rows. Generation refuses a mode on any other field. The generated query SQL implements the mode, and authored query SQL must implement the mode that its filter declares. Retain. |
| `filters[].required`, `filters[].default.last_days` | Application band of a query. Only a `range` filter on a timestamptz field can be required, and only a required filter has a default of at least one day. A read without the band reads the last `last_days` days, as of the statement. A read that sends the band states its `min`, and a band with no default is always sent. Retain. |
| `search.fields` | Application text fields of a query's server search. The request member `search` is one non-empty string, and a row matches if any field contains it in any case. Generation refuses a field that is not text, a repeated field, and an empty list. The search binds after the filters and before the cursor. Retain. |
| Filter `binding` and sort `max_fields` | The generated contract fixes these query rules. Filter bindings are `json_array` for lists, `json_range` for ranges, and `json_boolean` for is-null checks. |
| Query pagination and page limits | The generated contract gives the cursor version, JSON format, encoding, and input errors. The cursor carries the sort value and uses `id` to break ties. Requests accept 1 to 100 rows per page and default to 100. |
| `internal_relations.*.schema`, `.table`, `.cdc` | Application relation selection and event-publication policy. PostgreSQL owns relation shape. Retain. |
| Custom operation `type`, `visibility`, `permission`, `connection` | Application operation exposure and authority selection. Retain. |
| `transaction`, `automatic_retry`, `idempotent_by` | Application transaction and replay choices. `idempotent_by: claim` is the whole declaration of a claim: the engine claims the key in the [write log](#the-write-log). Validation refuses a `claim` object. Retain. |
| `input.raw_body_maximum`, `.envelope.minimum`, `.maximum` | Application input bounds. A command that claims its key uses the public envelope. The generator defaults the raw body limit to 1 MiB and accepts 1 to 100 inputs. The build requires a command envelope minimum of 1. Reads keep their declared minimum. |
| `input.line.minimum`, `.maximum` | Application input bounds. Retain. |
| Input `item_semantics` and count-bound `invalid` | Fixed per-item outcomes and input refusal. Derive. |
| Custom input and result types | Write the request and result in WIT. Use enums for closed value lists. Use named aliases for UUIDs, numeric values and timestamps. Keep field labels and other display settings in KCL, keyed by WIT field name. The input policy names the WIT idempotency and request correlation fields where the operation uses them. |
| Custom errors | Write error cases and payloads in WIT. Keep constraint mappings and error display text in KCL. Each mapping or text entry names a WIT error. |
| `relations[].schema`, `.table`, `.insert` | The compiler records each relation that the statements use. The Boolean `insert` indicates whether any statement inserts into that relation. |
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
The build stores each column default as the expression text that PostgreSQL returns from `pg_get_expr`.
The generator uses only the presence of a default to decide if a create can omit a field.
Integer keys (`int4` or `int8`) must be `GENERATED AS IDENTITY` or have a sequence `DEFAULT`.
The build refuses a plain integer key.
The database generates the integer id, and create returns it.
A request that supplies a database-generated id is refused.
Only database-generated keys can appear in `server_owned_fields`.
A primary key can also use a text type such as `text` or `varchar`.
Commands create rows for a text-key model and assign their IDs.
Clients never generate these IDs. The build refuses a generated create on a text-key model.
A text-key model declares `min_lengths` with `id` of at least 1, and its migration holds the matching `CHECK`.

Offline creates with integer keys replay by the write log’s `request_id`, not by `id`, and the client learns the id from the reply.

Generation writes these files for each package. A path below is a logical path: the file lies at the same path, without `generated/`, in the package's build output `packages/target/wamn/<package>`, which Git does not hold.

1. `generated/data/<model>.rs` holds one data function for each operation of the model. The function parses the scalars, calls the generated accessor, and returns the one generated refusal type.
2. `wamn-guest::data_access::error` owns the shared refusal type and statement error translation. Each export translates it into its WIT error.
3. `generated/component/<model>.rs` holds one module for each operation. Its `Action` trait has a default `run` method. The application implements the trait on its component. It can override `run` and call `default_handle` from the override. The export validates input before it calls the override.
4. `generated/wit/world.wit` holds the world `<package>:generated/generated`, which exports every operation of the package and imports what those operations call.
5. The `deploy` section of `generated/wamn.json` holds route policy, input schemas and component declarations.
6. `generated/data/sequences.rs` holds `sequences::<name>::next` and `sequences::<name>::peek` for each sequence that the package declares `callable`. The package has no such file without a callable sequence.

The shared crate `wamn-guest` holds the keyset cursor, the query page, scalar parsers, and statement error translation.
The compiled `wamn.json` lists each operation and its statement signatures under `compiled_operations`.
Each entry uses the local operation name as its key. The compiler emits no separate contract files, source maps, or native verifier rows.
`generated/openapi.json` describes the published HTTP interface with OpenAPI 3.1. GET parameters carry separate JSON values.
Field schemas use the authored label as their `title` and carry the authored `description` when supplied.
If the author omits the label, the title is the field name with spaces in place of underscores.
Every list schema has a maximum. Generated exports enforce page and changes limits before they call application code.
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
A sealed operation id is `<package>:<interface>/<operation>@<version>`, for example `platform-fixture:widget/list@2.2.0`.
WIT packages, component worlds, contracts, the files under `generated/`, the clients, grants and the statement sets of the host carry the sealed id.

The compiler derives sealed identities from the package and base declarations.
Publication, admission and clients read those compiled facts.
Workflow nodes name a sibling and export in the application's workload.
A web page keys `onOpen` and `onFill` by the operation reference.
Release tests use the version in the compiled package manifest to resolve an operation reference.

The manifest member `routes` sets how a generated route is published:

- `auth_modes` is the authentication modes of each route. It defaults to `["pat", "session"]`.
- `path_prefix` starts each path, such as `/overlay`. It defaults to none.
- `id_prefix` starts each attachment id. It defaults to none, which gives `<model>-<action>-http`.

A query that names an undeclared sort refuses with `invalid_input` on the field `sort`.
When the request omits the sort, the query uses the model's default sort.
If the query declares selectable sorts, they must include the model's default field and direction.
The sort field must be non-null and have a type that the cursor supports.
The default authored SQL file must match the default field and direction.

Guests send SQL text and parameter values through `wamn:postgres@0.4.0`.
The `statements` interface lends the host operation transaction through `operation-transaction()`.
Its handle exposes `query` on the `wamn_app` login.
The guest handle exposes no transaction completion methods.
Every composed member borrows the same operation transaction.

The [trust rulings](#application-sql-trust) govern application SQL.
Leave transaction completion to the host.
A guest that sends `COMMIT` can commit part of the operation and set another caller for its own later statements.
After a guest `COMMIT`, a later failure can reach the caller as an ordinary refusal while earlier writes stay committed.

The commit and rollback batches do not test which transaction they end.
A write whose application SQL ends the transaction still answers `outcome-unknown`, because its commit batch calls `platform.require_caller` before `COMMIT`, and that function refuses with no caller.
A read has no caller check, so its commit succeeds.
The caller settings apply only to their own transaction.
After a guest `COMMIT`, a statement sees no caller until one is set again. History triggers and row policies refuse statements with no caller.

Each query returns column names, a stream of rows, and a closing result.
The caller consumes the rows, then awaits the closing result to learn whether the query succeeded.
A statement error closes the guest handle. The host can keep the connection for rollback and reset.
Dropping the stream early aborts its query and destroys its connection.
The host buffers a bounded number of rows and applies the statement timeout.
It imposes no row limit.
Generated accessors carry their SQL bytes. The host resolves no statement names and stores no admitted statement sets.
Generation refuses PostgreSQL values that the production `wamn:postgres` type contract cannot represent.
The compiler stores described statement facts in the compiled operation description.

The generator default for a base package command is one SQL statement that validates and writes.
Review authored commands against the same rule. SQL returns the outcome and its details, and the guest maps them without repeating database predicates.

Two exceptions keep statements separate. A parent lock precedes a fresh read.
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

The compiler trusts authored SQL. It warns when an operation references a reserved control table.
The compiler does not apply the generated delete mode to authored SQL or restrict writes through views or to history tables.
PostgreSQL rejects writes and row locks when a read operation runs in a read-only transaction.

The compiler emits SQL and checks it against committed SQLx descriptions before it writes the bindings.
A live refresh runs SQLx describe against the verification database and writes the evidence.
This includes authored SQL, each fixed list sort, and changes statements.
The build checks parameter counts and types, selected column names and types, and compatible nullability.
PostgreSQL plans determine whether a statement writes or locks rows.
A call to an authored routine counts as a write even when its plan has no write node.
Deployment support for routines is still incomplete.
The compiler generates no application grants and does not plan under derived grants.

Generated metadata binds schema requirements, SQL identity, and generator provenance.
Publication and deployment record source commit attribution outside tracked generated bytes.
An unchanged overlay can remain compatible with an additive base when those requirements still hold.
A matching schema alone does not establish operation or business compatibility.

## Inputs, queries, and transactions

Code sends mail and makes HTTP, Kubernetes API, and NATS requests before a database transaction begins or after it ends. This rule applies to all network calls. It limits the time that code holds row locks and pooled connections. It also prevents slow or failed calls from deciding a commit.
A [topic message](platform-services.md#publish-a-topic-message) follows the same rule: the host keeps it with the transaction and sends it after the commit.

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

The host begins the item's transaction when the admitted operation declares one: a command or event handler with `transaction = explicit_per_input`, or a generated create, update or delete.
Commands and handlers default to this setting even without SQL of their own. An overlay can call a base command in the same transaction.
The build refuses `transaction = None` for a handler or claim command that declares SQL or has the same name as a pinned base operation.
This check does not look at pinned base operations with other names, because the build cannot tell which export calls them.
The base obtains its SQL handle through its own `operation-transaction()` import.
If the operation has no transaction, this call fails with `permission-denied`.
The host then logs one error. It names the operation that the host called and says to declare `transaction = "explicit_per_input"`.

The host owns begin, commit, rollback, and connection cleanup.
An error, trap, cancellation, or deadline destroys unfinished transaction state before another request can acquire the connection.
Queue lease renewal keeps a connection guard from the start of its transaction through commit or rollback.
Shutdown cancellation destroys that connection, so the pool cannot retain its open transaction or row locks.
OAuth refresh and the authorization callback commit a lease in the project token row and release the database connection before provider I/O.
The callback checks the initiating user's admin rights in the system database before the claim and again just before publication.
Both checks run outside project transactions. Loss of admin rights causes a refusal. A database error or timeout fails the check.
Neither outcome publishes a token.
A separate transaction verifies the claim and commits the token and event together.
Serialization and deadlock errors reach the caller without an automatic transaction retry.

### Application SQL trust

These rulings of the owner (2026-12-10) decide what the platform defends against.

1. Application SQL is trusted inside its own project database. Installing an application into a project accepts that risk. The platform still defends against users, and it keeps orgs, environments and projects apart by database.
2. History and stamp columns can carry a caller that application SQL set.
3. An application reads platform tables directly. It writes platform data only through functions that the platform defines.
4. No reply goes out before the commit of a read answers. A read stays three database trips and a write four.

The begin batch, which sets the caller, and the write log claim stay SQL text with values escaped by PostgreSQL's literal rules.
The owner names them as exceptions to the rule against building SQL text from values.
The `platform.finish_write_log` call of the commit batch is part of the write log claim exception.
These exceptions keep the begin of a transaction to one simple-protocol message.
The owner names one more exception: `crates/env/src/capture_sql.rs::ensure_publication`.
PostgreSQL takes no parameters in `GRANT`, `CREATE PUBLICATION` and `REVOKE`, so this function escapes each name and value into the SQL text.
There are no other exceptions.

### Guest session reset

The host uses one round trip to end the guest transaction and reset the session.
After `COMMIT` or `ROLLBACK`, the batch runs `RESET ALL` and sets the session statement timeout again.
If the batch succeeds, the host returns the connection to the pool.
If the reset fails, the host closes the connection.

Apps share the project pool. Reuse of prepared statements requires the same PostgreSQL session, app, and bound search path.
If the cache owner changes, the host clears a populated cache before guest SQL runs.
A clear adds one round trip.
Changing `written_join_order` adds no round trip. A generic plan is a plan that PostgreSQL can reuse with different parameter values.
A cached generic plan keeps its previous join order until PostgreSQL plans the statement again.

After a deploy changes a prepared statement's result columns, one call per connection can fail.
The guest receives the `query-error` variant of the WIT type `pg-error` with SQLSTATE `0A000`.
A missing prepared statement gives the same variant with SQLSTATE `26000`.
In both cases the host closes the connection and returns the error without a retry.

The HTTP response depends on how the operation returns the error.
If the guest returns a terminal error for a single write request, the HTTP status is 500.
The response uses the guest's error code, or `terminal` if the guest supplies no code.
Inventory writes such as `inventory.open` return HTTP 200 with the request element's error code `internal_error`.
On reads such as `inventory.current`, the host cannot finish the transaction after it closes the connection, so ingress returns HTTP 503 with `execution-failed`.

An open guest transaction can overlap a deployment because the host takes no schema lock at guest begin.
A change to the search path within a transaction can also cause SQLSTATE `0A000`.

Later transactions of the same app can read that app's cached statement text on the same connection.
Apps must pass user data as bound parameters and keep it out of SQL text.

A parse-time setting affects how PostgreSQL interprets SQL. Examples include `transform_null_equals`, `DateStyle`, and `TimeZone`.
If an app changes one with `SET LOCAL` and prepares a statement, a later transaction of the same app can reuse the analyzed statement.
PostgreSQL drops the local setting at commit. The host cannot see it afterward and does not inspect guest SQL.
The effect stays within one app because it owns its cache. PostgreSQL stores row security policies already analyzed, so access rules stay in effect.

This preserves the session cleanup and host deadlines from audit finding C1-03 (`wamn-cjmrb.87`).
The original audit is in Git history at `a55ac92e4:docs/plan/audit.md`.

### The write log

`platform.write_log` holds the idempotency record of every create, update, delete and command in one project database.
The first project migration installs it, so no application migration names it.
It has no project column and no row policy, because the database is the project, and no record history: the rows the work writes carry the actor.
`wamn_app` holds no privilege on it. The host claims, reads, finishes, completes and releases keys through the `SECURITY DEFINER` functions `platform.claim_write_log`, `platform.read_write_log`, `platform.finish_write_log`, `platform.complete_write_log` and `platform.release_write_log` of [project migration 0002](../../deploy/sql/project/0002_write_log_functions.sql). Each function changes or reads the table with one statement, so its waits, conflicts and errors are those of that statement.
`platform.complete_write_log` stores the result in an open claim. A two-step claim completes through it in its own statement.
`platform.finish_write_log` completes the claim in the commit batch. It first calls `platform.require_caller`, which refuses with SQLSTATE `WAMN3` when the transaction has no caller.
The commit batch of a write with no claim calls `platform.require_caller` itself, so the check adds no round trip.
The begin batch always sets the caller, and the caller ends with the transaction. So no caller means that application SQL ended the host transaction, with `COMMIT` alone or with a new `BEGIN` after it.
The host then reports `outcome-unknown`, and the claim stays open, as an [unfinished claim](#the-write-log) does.
Its key is the claim operation without its `@version`, for example `platform-fixture:widget/create`, and the idempotency key.
The key is the input field that the route's `idempotency` names: `idempotency_key` for a create, and `value.idempotency_key` for a command item.
An update, a delete, and any other route without a key field key each item by its `request_id`.
Every host pod of an environment claims keys in the same project database. So a repeated key that reaches another host pod gets the answer that the first pod gives: the stored result, or the state of the open claim.

A transactional event handler uses the message ID as its key.
The concrete operation owner handles claims for creates, updates, deletes, commands and event handlers.
The PostgreSQL owner serves HTTP calls and workflow nodes. The edge owns its SQLx SQLite claims.
Generated application exports contain no claim implementation.
The operation boundary invokes each new item alone and returns stored results for completed keys.
For an operation that declares a transaction, the host opens one transaction per item.

1. The host sends `BEGIN ISOLATION LEVEL READ COMMITTED`, caller identity, session configuration, the `wamn.transaction` message, and the claim insert through `platform.claim_write_log` in one batch. If another transaction holds the key, the insert waits. If that transaction commits, the insert claims nothing.
2. If the insert claimed nothing, the operation owner reads the conflicting claim in a separate statement. If the claim disappeared, the owner retries the insert. A matching request gets the stored result if one exists. A different request gets `idempotency_conflict` with the detail `{field, intent}`. If the owner reads a claim, the host rolls back and the retry runs no work.
3. If the insert claimed the key, the component does the work in the same transaction. The operation owner stores the result in the claim through `platform.finish_write_log`, and it commits with the work. A refusal rolls back, and the claim goes with it.

Before guest SQL, the host emits one transactional `wamn.transaction` message in each host-managed write transaction.
It carries `depth` and, when available, `user`, `app`, `traceparent` and `tracestate`.
The same batch sets `wamn.transaction_sent` to `1` for this transaction.
The reader uses the first such message before the rows. Without valid metadata it omits `actor` and sets `depth` to zero.
It sends a valid trace in the [headers of each event](platform-services.md#events).
Any database role can emit this record. Never use it to authorize a call.

The begin batch carries the key and request hash as escaped literals, just as the commit batch carries the result.
The host runs both batches and the work on the same connection.
The [execution path](execution.md#native-dispatch) describes the transaction.

Counter set, pattern set, and generated delete know their complete success result before the work.
The host stages that result and records it when the operation finishes.
The claim stays open until host commit, including when its result is known in advance.
The delete result is `{"value":{"outcome":"deleted"}}`.
A refusal still rolls back the work and the claim.

The component calls `wamn_guest::postgres_statements::operation_transaction()` to borrow the host transaction through `wamn:postgres` 0.4.0.
An external-only claim command sets `transaction = None`. It claims in two steps on a host connection of its own. The host begins the claim before the call and finishes it afterwards.
An event handler with `transaction = None` makes no claim.
Keep external calls outside SQL transactions as a development practice. Split SQL work and external calls into separate operations.
The host does not enforce this practice. Each operation receives the external connections declared by its component.
A begun claim has a null `result` until it finishes.
An unfinished claim answers `in-progress` until its age exceeds `MAX_HOST_CALL_DURATION` plus five seconds for clock skew, or 35 seconds in total.
After that boundary it answers `outcome-unknown`. A late completion can still record its result.
Outbound HTTP requests end at least one second before the invocation deadline.
Integration exports and blob storage calls end at the invocation deadline.
A commit whose answer is lost also leaves its outcome unknown.

The host keeps the unfinished claim for an [unknown outcome](execution.md#unknown-outcome) of an HTTP request or topic message outside a host transaction.
Otherwise a refused item leaves no row, so its key is free again, and a later different request under that key does its work.
A retry that answers a stored result commits nothing, so no event publishes a second time.
When the write-log insert claims a key, it returns the supplied `idempotency_key`. An application row insert returns the new row's ID through `RETURNING`.
No application table implements or references the claim. The stored result names the rows that the work wrote.
A retry with a matching request and a stored result returns that result in full.
The [retention task](#retention-task) deletes claims older than 30 days, using `created_at`.
This retention period exceeds the longest call by a wide margin.
A result can finish late within that period without a separate claim identifier.
The write log provides idempotency protection, which prevents repeated work for the same key.
Record history carries the actor and provides the audit.

The host also provides `wamn:operation/operation@0.1.0` for the separate route component.
Only the route component imports `wamn:operation`.
The host binds its workload to a component in the loaded release before serving calls.
Package members that import `wamn:postgres/statements` need only the PostgreSQL WIT package path.
The `wamn:postgres@0.4.0` package has no dependency on `wamn:ingress`.

`invoke-write` takes the caller handle from `authenticate`, the attachment ID, the sealed operation ID, the invocation context and the request batch.
The caller is optional for an operation that registers no grant.
An absent caller on a granted operation returns `grant-denied`.
The host reads the idempotency field from the operation policy and validates all request elements before it claims a key.
All items share one deadline. If the deadline passes before an item starts, the host claims no key for that item.
If an HTTP write response exceeds the ingress memory limit, the host stops the batch and returns `response-too-large`.
Earlier commits remain available for replay.
The host creates a delivery ID for each new operation and binds its identity.
It calls the typed export and commits a matching result that contains a value and no error.
It rolls back the claim after a matching result with an error or without a value.
If PostgreSQL rolls back an HTTP commit, the host returns an error for that item and continues the batch.
The host also continues after a write log completion error.
A retry with a completed key returns the stored result with the current `request_id`.
After the write phase, the host signs the answers of committed or replayed items.
If signing fails, the host returns an error for the request.
For transactional operations, member SQL handles borrow the same transaction.
Dropping the store rolls back an unfinished transaction and clears its authority.

A read calls `authorize` with the caller handle and sealed operation ID.
The host makes sure of the caller and its grant.
It captures `pg_current_wal_lsn()::text` before the operation snapshot in the same setup batch.
It opens the read transaction and claims no write-log key.
`wal-position` returns the saved value without a database call.
`finish-read` commits the transaction and records its delivery outcome.
A read emits no transaction message.
`invoke-write` on a read operation returns `reads-claim-nothing`.

PostgreSQL failures carry `postgres(pg-error)`.
Unfinished claims return an `in-progress` answer until the maximum call duration plus five seconds for clock skew.
After that they return `outcome-unknown`.
An unread commit answer also returns `outcome-unknown`.

The request hash covers parsed JSON with sorted object keys.
It leaves out `request_id` and the route's key field.
The hash bytes include the `sha256:` prefix.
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
`wamn build` looks for a `(field, id)` index for each allowed sort field.
When the sort field is `id`, its primary-key index suffices.
For a missing index, the warning lists the operation, table, and index key columns in order.
Its typed `run` export returns the page. The host converts it to a JSON outcome and retains the WAL position.
The generated `query` action declares a `limit` that defaults to 100 and accepts 1 to 100.
The query's typed export fills the default and refuses a limit below 1.
The entry refuses a limit above the declared maximum or the platform ceiling before the query runs.
An application query uses `query` on the handle from `statements.operation-transaction()`.
The entry gets the WAL position that the host saved during setup.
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

1. Call a base export to change base-owned state. A member can read or lock base relations through SQL. [Inputs, queries, and transactions](#inputs-queries-and-transactions)
2. Exports read the database to make sure that their preconditions hold. A sibling shares data but keeps separate memory and can forge any record it passes.
3. Authorization is the ACL row for the entry, on both sides: required = {entry}, held = the role's rows. The call graph never adds to or subtracts from either. What the entry reaches is the author's responsibility and the admin's information.

Two ways to do it wrong: define the linker per request instead of per digest; or let members import different `wamn:postgres` versions, which would mean N ABIs. One version per release is the rule.

Composition preserves ordinary operation calls. Each callee obtains its SQL handle from its own import.
No transaction handle crosses a component boundary. Base-declared WIT imports remain ordinary dependencies.

A key identifies one request to one operation. Base and overlay entry points claim keys under their own operation names.
An overlay that calls a base export routes callers to the overlay entry.
The request hash covers the canonical item without its request ID or caller key.
The write log stores the operation without its version, so a retry across releases of the same operation returns the stored result.

The project database owns the log. Its columns, grants, and audit behavior are described in [The write log](#the-write-log).

A second caller waits at step 2 for the whole of the first caller's work. A lock or statement timeout there ends the second caller's transaction; its item outcome is the platform's timeout refusal, and the client retries.

- `invoke-write` exists only on the entry's import instance. Publish refuses a member that imports it. Publish also refuses an application that supplies its own `wasi:http/handler` export.
- The transaction is keyed by Store, never by member instance. Base and overlay share one invocation, one connection, one commit, and the overlay still sequences base-exported steps before, between and after its own as component-model calls. A package with its own database (analytics) gets its own connection and transaction, as today. A cross-application call is host-mediated through the router with no shared transaction, as today.
- Every member executes SQL through its borrowed host transaction.
- At runtime, the host checks the caller's operation grant at admission.
- The composed application's digest depends on its source bytes. The separate route component has its own digest pin.
- `authenticate` returns an opaque caller handle. The host checks that handle and owns the delivery ID, request hash and result settlement.

The host validates every request element before it runs a batch.
Each element has its own claim and transaction. A failure in one element leaves earlier committed elements in place.
A retry returns stored answers for committed elements and claims the remaining keys.

The [write log](#the-write-log) section defines unfinished claim responses, late completion and retention.

## Numbering

A document number is a rendered text, such as `P-00000017`.
PostgreSQL renders each number in the application's operation transaction.
An unkeyed counter uses a PostgreSQL sequence by default. Concurrent transactions can take numbers without waiting for each other to commit.
A rollback leaves a gap. Add `gapless` to an unkeyed counter to hold its row lock until the transaction ends and return the number on rollback.

### Declaration

The package declares numbering in `wamn.k`:

- `sequences` names each number sequence and gives its default `pattern`. `callable = True` gives the package's commands the generated `sequences::<name>::next` and `peek`.
- `number = "<sequence>"` on a model field makes the generated insert fill that field with the next number.
- `role = "actor"` on a model field makes the generated insert fill it from `wamn_authority.current_principal_id()`. The generated update fills a field named `updated_by` in the same way and never changes another actor field.

An overlay is a model whose `owner` is another package. It inherits the owner's `number` and actor declarations, even when it declares no `fields`. The build reads them, and the sequence patterns, from the compiled manifest of the base build. The generated overlay insert numbers and stamps the inherited fields, and the generated overlay update fills an inherited `updated_by`.

Generation refuses these declarations:

- A pattern that does not parse, and a sequence name that is not an identifier.
- A field that names an undeclared sequence, a field that has both `number` and `role`, and a model with two numbered fields.
- A numbered field that is not `text`, `int32` or `int64`. An integer field takes a single unkeyed decimal counter without padding. It can use `gapless`.
- An actor field that is not a `uuid` field named `created_by` or `updated_by`.
- A pattern key that is not a field of the numbered model. The field cannot be `bytes` or `json`, and the `create` operation must write it.
- A numbered key field, whether the client or the database supplies the id.
- A counter with `per=` on the key field of its model.
- A generated operation that lists a `number` or `actor` field as writable, including an inherited field.
- In an overlay, a numbered field, an actor field or a pattern key that the relation owner does not own, and a declaration or sequence pattern that differs from the owner's.
- A package with models that lists `local` in `targets`.

### Pattern

A pattern is literal text and tokens:

| Token | Meaning |
| --- | --- |
| `{seq:<counter>}` | One counter that never resets and can leave gaps. |
| `{seq:<counter>,gapless}` | One unkeyed counter that returns its value on rollback. |
| `{seq:<counter>,reset=<key>}` | The counter starts at 1 for each distinct key. |
| `{seq:<counter>,per=<key>}` | One value for each distinct key. The first call assigns it and later calls reuse it. |
| `width=N` or `0N` | The counter is padded to the width. A longer value is not cut. |
| `pad=C` | The pad character. The default is `0`. |
| `hex` | The counter renders in upper-case hex. |
| `{field:<name>}` | A field of the record, as text. |
| `{date:FMT}` | The transaction time as `YYYY`, `YY`, `MM`, `DD`, `WW` (ISO week), or `Q`. |

A `<key>` is a field of the record, another counter of the same pattern, or `date:FMT`.
The parser refuses `gapless` with `reset=` or `per=`.
Date parts use the transaction time in UTC.
When a pattern holds `WW`, its `YYYY` and `YY` parts, and its `reset=date:YYYY` and `reset=date:YY` keys, use the ISO year: the year that holds the ISO week.
For example, 2027-01-01 is in ISO week 53 of 2026, so it renders `2026` and `53`.
For example, `B{seq:batch,per=batch_id,width=4}-{seq:line,reset=batch,width=3}` gives `B0001-001` and `B0001-002` for the first batch.

### Rendering

Call `platform.next_number(sequence_name, keys)` in the statement that needs the number.
Use `json_build_object` to pass named keys as text.
Omit the second argument for a pattern without keys.

```sql
INSERT INTO purchase_order (number, site)
VALUES (platform.next_number('purchase_order', json_build_object('site', $1::text)), $1)
RETURNING number;
```

For a multi-row insert, put the function call in the expression for the number column.
PostgreSQL calls it for each row that needs a number.
A generated model create calls it inside the insert for a numbered field.
The order in which one statement assigns numbers to its rows is unspecified.

PostgreSQL resolves the sequence by name and by the application that `wamn_authority.current_app()` returns.
Rust parses patterns when a writer stores them.
PostgreSQL renders the stored parts and applies the current pattern on the next call.
It checks all required keys before taking a number.
It takes counters in name order after any counter that supplies their key.
Use `platform.peek_number(sequence_name, keys)` to read the last issued number without advancing it.
For an unkeyed counter that uses a PostgreSQL sequence, the last issued value includes numbers taken by transactions that roll back.

The functions return these SQLSTATE values:

- `42704` for an unknown sequence of the bound application.
- `22023` for an invalid keys object, a repeated key, or a missing, empty or non-text required key.
- `22004` for a required key with a JSON null value.

`platform.peek_number` returns SQL null when a counter issued no number.
The guest accessor returns `P0002` for that result. The operation can still take a number in the same transaction.
A refusal from `platform.next_number` or `platform.peek_number` ends the transaction, so check the key values before the call.
Generated guest accessors take a key struct with the fields that the default pattern names.
Each accessor calls the corresponding SQL function once in the existing operation transaction.

### Counters

`platform.number_sequence` holds one row for each application and sequence name, with its pattern and parsed parts.
`platform.number_counter_state` holds one row for each sequence, counter, and key value.
For a row-backed counter, `value` holds the next value or the value assigned to a `per=` key.
The key `''` holds the next value for a `per=` counter.

For an unkeyed counter without `gapless`, the row names a PostgreSQL sequence in `platform`.
The project database owner creates the object when environment apply or the pattern route writes the pattern.
The application role has no privilege on the backing row or sequence object.
`platform.bump_counter` checks the bound application and calls `nextval` as the database owner.
The `platform.number_counter` view provides the last issued value and the next position.

During the first apply with this schema, an exclusive lock waits for writes from the old counter functions to end.
The database owner creates each sequence object at the stored next value and replaces the old write path in the same transaction.
Later applies leave those positions alone.
Project setup parses existing patterns before it installs the renderer.
An invalid stored pattern causes setup to roll back.
An application reset keeps number patterns and restarts counters at 1.
Counter-set claims survive reset within the write log's retention period.
A retry of a retained claim returns the stored result and leaves the counter at its current position.
Older guests use the same SQL function signature for allocation.
Their peek reads the view's `value` as one past the last issued value, within the range the old counter could issue.

Env apply creates the `platform.number_sequence` row of each sequence that a package declares.
The row belongs to the application that the `apps` map of `env.yaml` names for the package.
Two packages of one application that declare one sequence with one default pattern share one row.
A row that exists keeps its pattern, so an edited pattern survives every apply.
Two packages of one application can declare one sequence name only with one default pattern.
If the patterns differ, env apply refuses before it writes anything, and the refusal names the application, the sequence, and the two packages.
The `apps` map of `env.yaml` decides which packages form one application.
The test reads only the package declarations, so a row with an edited pattern does not refuse.
`wamn dev --env env.yaml --overlay-root packages/fixtures/platform_fixture` deploys through the same control routes.
Environment apply creates the number sequence rows.

### Setting a counter

The application host route `number_counter.set` sets the next value of one counter.
A holder of `admin` can call it, and so can a role that holds the operation as a permission row.
The request names the application, the sequence, the counter, the key, and the value, and it carries a request id.
The application must be a name in the `apps` map, and the route answers `invalid_input` for another name.
The value is 1 or more.
The route runs under the caller and claims the request id in the write log.
`platform.set_counter` uses a row lock for row-backed counters.
For a PostgreSQL sequence, it uses a transactional restart, which waits for active allocations and peeks on that counter.
The restart changes the next value and preserves the last issued value for peek.
A companion sequence stores the last issued value across the restart.
Peek reads both sequences under the allocation sequence's lock, even in a `REPEATABLE READ` transaction.
A retry of a committed set returns the stored `value`.

The route refuses a `per=` counter, whose values never change.
The route declares `invalid_input`, `sequence_not_found`, `counter_not_found`, `counter_assigned_per_key`, `idempotency_conflict`, and `permission_denied`.
The host uses HTTP 403 `permission-denied` when it refuses the route grant. [Host-run routes](execution.md#host-run-routes)

Guest numbering SQL resolves the sequence through the caller settings of the transaction.
The counter-set host route validates the requested application against the release and resolves its sequence id.
`platform.set_counter` requires a transaction bound to the sequence's application and the registered name for `number_counter.set`.
The function compares the part of the operation name before `@`.
PostgreSQL checks the application first and refuses either mismatch with SQLSTATE `42501`.
The route reports that refusal as `permission_denied`.

- `per=` looks up `(counter, key_value)` without a lock because mappings never change. On a miss, `assign_counter(sequence, counter, key_value)` takes a `pg_advisory_xact_lock` for that key and looks again. The function returns the existing mapping or takes the next value from the `''` allocator and inserts the key row. Two concurrent misses for one key allocate once, so `per=` has no gaps. The first line of a batch takes the allocator lock. Each later line takes only its own counter lock.

- Name-order locking within one call means two patterns on one sequence cannot deadlock each other. Two operations that insert into two models in opposite order can still deadlock on two sequences; Postgres detects it and one retries. The plugin guarantees no more than that.

- `sequences` defines a name and a default pattern. Environment apply creates the `number_sequence` row if it is absent. The admin owns the pattern after creation, and environment apply keeps it. A sequence needs no model field or declared caller. Its keys can use values from outside the model.

- Every sequence a package declares is callable from any of its commands (`sequences::<name>::next` and `peek`). No build refusal depends on whether a field or a command uses it.

### Changing a pattern

The application host route `number_sequence.set` changes how a sequence renders future numbers.
The caller needs the `admin` role or a grant for this operation.
The request carries a request ID and names the served application, the sequence, and the new pattern.
The route changes the stored pattern and returns it as `pattern`.

The route answers `invalid_input` on `pattern` for empty text, a NUL character, or invalid pattern syntax.
If the new pattern reuses a counter name, it must keep that counter's option and key.
The route answers `pattern_counter_changed` if the new pattern adds, removes, or changes `gapless`, `reset=`, or `per=` for that counter.
A retired counter keeps its allocation policy from its most recent pattern.
The route checks the counter options first.
It then answers `pattern_fields_added` if the new pattern names a field outside the stored pattern.
Generated commands pass only the fields that the default pattern names.
The pattern can use a new counter name. It can also change the width, pad character, hexadecimal format, or literal text.
If the stored pattern is a single unkeyed decimal counter without padding or other text, the new pattern must keep that form.
The route answers `pattern_requires_bare_counter` if the new pattern changes that form.
The other declared refusals are `sequence_not_found`, `idempotency_conflict`, and `permission_denied`.

Pattern edits take an exclusive advisory lock on the sequence.
Counter edits take a shared advisory lock.
`platform.set_pattern` locks the sequence row with `FOR UPDATE`.
`platform.set_counter` locks it with `FOR SHARE`.
Counter edits for different keys on the same sequence can proceed together.
A counter edit waits for an uncommitted pattern edit.
The pattern route claims the request ID in the write log under the caller.
It reads the stored pattern and calls `platform.set_pattern` in the same transaction.
`platform.set_pattern` requires a transaction bound to the sequence's application and the registered name for `number_sequence.set`.
The function compares the part of the operation name before `@`.
PostgreSQL checks the application first and refuses either mismatch with SQLSTATE `42501`.
The route reports that refusal as `permission_denied`.
A retry of a committed request returns its stored result.
The stamp and history triggers record each change to the stored pattern.
In a write operation, each number uses the pattern that is committed when the renderer reads it.
A pattern change can take effect between two numbers in the same posting.
Read operations use `REPEATABLE READ` and can keep the old pattern after an edit commits.
PostgreSQL sequence progress is visible outside the read snapshot.
The destination model checks the resulting number when an operation uses it.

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

The [manifest validation](../../crates/package/src/manifest.rs) refuses a missing key, a key on an overlay model, and a repeated name.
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
Both platform installers apply this shared file every time.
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
The compiler reads columns from the describe catalog and orders them by name in the generated functions.
A later column or stamp declaration change appends another migration.
That migration replaces the selected functions and removes triggers that the declaration no longer needs.
SQLx executes authored and generated migrations in one version sequence under the restricted migration login.
Apply does not read or compare installed trigger text and does not repair drift on replay.
The catalog reader reads the relations selected by the compiler.

### History tables and the log trigger

Each relation whose retention is not `"none"` keeps a log in its own history table.
The history table is `<relation>_history` in the schema of the relation.
`wamn_history.create_history_table` defines the table shape. [History table SQL](../../deploy/sql/record-history.sql)
A package relation gets no `project_id` column.
Platform relations use `wamn_history.log_row_change` as their `AFTER INSERT OR UPDATE OR DELETE` row trigger function.
Package relations use a generated function named `wamn_history.<schema>__<relation>_log()`.
These functions write history entries in the same transaction as the change.
They use the history table owner's privileges and record the actor of the base table write.

An entry has these columns:

- `position`: the per-row position, a `bigint` identity value that the function allocates under the row lock. Positions rise for each row, and gaps are allowed.
- `id` identifies the entry. PostgreSQL generates it with `uuidv7()`. A table that shows these entries uses it as the row key.
- `row_key`: a JSONB object of the primary key columns.
- `type`: `insert`, `update`, or `delete`.
- `operation`: the source of the write, from `(wamn_authority.current_identity()).operation`.
- `changed_by`: the actor, from `wamn_authority.current_principal_id()`.
- `changed_at`: the one time of the entry, from `transaction_timestamp()`. Retention expires entries by this time.
- `transaction_id`: the 64-bit value of `pg_current_xact_id()`, stored as `bigint`.
- `before` and `after` hold JSONB images of the row or its changed columns.

Every column is `NOT NULL`, and the primary key is `(row_key, position)`.
A CHECK on `operation` accepts three shapes only: an operation token, `wamn:<component>`, and `admin:<kebab-purpose>`.
The CHECK matches each shape by its grammar pattern.
The platform binding owns the closed component list, so a new component needs no change to a history table.

The function refuses a write that it cannot log:

- A write with no bound `wamn_authority.current_principal_id()` raises SQLSTATE `55000` with the message `actor-required`, as the stamp function does.
- A write with no bound `(wamn_authority.current_identity()).operation` raises SQLSTATE `55000` with the message `operation-required`.
- A write to a relation with no primary key raises SQLSTATE `55000` with the message `history-key-required`.

Entry contents:

- An insert records the resulting values of included columns in `after`, with `{}` in `before`. The insert image is the starting state for reconstruction.
- An update records the prior and resulting values of included columns that changed. This includes changes to stamps and the revision column.
- A delete records the prior values of included columns in `before`, with `{}` in `after`.
- An update that changes a primary key column writes a delete entry under the old key and an insert entry under the new key. The shared transaction id links the two entries.
- On a shared relation, the trigger reads `OLD` and `NEW`, which hold the effective base and overlay row. An overlay change therefore captures the complete row without a change to the public input or result of the operation.
- An overlay change to a base relation writes to the history table of that relation, and the overlay declares nothing.
- Every entry records an actor and an operation. The `columns` selection controls row metadata only, not log contents.
- The per-row position orders entries. The transaction timestamp does not order concurrent changes and repeats within one transaction.
- A rolled-back change leaves no entry. A failure while the function writes the entry rolls back the change. An idempotent replay that returns the original result appends nothing.

The event envelope `txid` holds the low 32 bits of the entry transaction id.
The join from an event to its entries is therefore exact within one transaction id epoch.

`wamn_history.row_image(record)` renders full rows for entries and [history reads](#history-read).
The first argument of the shared log trigger sets retention. Each later argument names a column to omit from stored images.
An update to an omitted column still records the actor and operation.
Generated log functions use `wamn_history.timestamptz_image` for timestamp values in update images and keys.
Both functions render finite `timestamptz` values as UTC RFC 3339 with exactly six fractional digits and a `Z`.
Every other value keeps the `to_jsonb` spelling.
The log function and the stamp function compare row values as JSONB text, so a change of numeric scale alone is a change.
The generated functions of a package relation compare each column as text, with the same result.

`platform.credential_history` keeps credential metadata with unlimited retention.
`platform.credential_value` stores the encrypted value without a history table.
Among the project runtime logins, only the platform login can read it, as with `platform.pat_history`.
A primary key column of type `timestamptz` keeps the canonical spelling in `row_key`, so every entry of one row has one key.
Such a change moves the stamps and writes an entry. A true no-op moves no stamp and writes no entry.

The log function calls `row_image` with the privileges of the migration login that owns the generated log function and its history table.
[`deploy/sql/record-history-app-grants.sql`](../../deploy/sql/record-history-app-grants.sql) grants `wamn_app` schema access and permission to run `row_image` and `timestamptz_image`.
Both installers apply it after the shared record history schema and before the numbered migrations.
Package apply uses the installed helpers.

Generation refuses these declarations:

- A model table, internal relation table or internal relation key whose name ends with `_history`.
- A logged relation whose longest derived history object name has 64 bytes or more. The longest name is `<relation>_history_transaction_id_not_null`, so the name of a logged relation has 31 bytes or fewer. The refusal names the relation.
- A logged relation with no primary key. Each entry keys the row by its primary key columns.

No generated `update` or `delete` exists over a history table, so no application operation can alter an entry.

The generated history migration creates each logged relation’s history table under the restricted migration login.
Generated history changes retain existing history tables and entries.
It records the CDC exclusion of each history table in `wamn_cdc_exclusion`, as it records an internal relation.
The exclusion row names the package that owns the relation, and its relation id is the history table name.

The generated migration installs one `wamn_record_history_log` trigger on each owned logged relation.
The trigger runs `AFTER INSERT OR UPDATE OR DELETE` for each row and executes the generated function `wamn_history.<schema>__<relation>_log()` with one argument, the retention.
The function names the primary key columns, the relation columns, and the history table in static SQL.
For inserts, deletes, and primary-key changes, it calls `row_image`, which reads `pg_type` and `pg_attribute` to find timestamp columns.
It ignores the argument, which the retention run reads. A platform relation runs `wamn_history.log_row_change` with the same argument.
A retention of `"none"` removes the trigger, and the history table and its entries stay.
A retention change produces a new generated migration that replaces the log trigger.
Development and deployment execute the same immutable migration files.

The catalog reader skips every relation whose name ends with `_history`.
It reads none of its columns, constraints, indexes, sequences, triggers, rules, or policies.
The schema state id therefore stays the same when a relation starts or stops logging.

The generator recognizes the history table of each logged model by its name, and it adds no history table to the catalog.
It takes the history columns from [`wamn_package::record_history::HISTORY_COLUMNS`](../../crates/package/src/record_history.rs).
Authored SQL analysis and the required schema contract use that column list.
A custom operation cannot require or map a constraint of a history table.
The compiler writes history DDL as immutable files under `history/`.
Authored `migrations/` and generated `history/` share SQLx versions and checksums.
Each generated migration records the authored versions it follows.
An authored version change appends a history checkpoint even when its trigger definitions stay the same.
The compiler uses these immutable source checkpoints and committed migrations to refuse insertions below an existing version.
Publication also compares the sequence with earlier package artifacts.
Platform initialization installs the shared history helpers.
Apply executes the emitted files through SQLx and records each successful version.
On an existing project, apply the app history migration first.
The next environment apply revokes direct app writes to its history tables and access to their position sequences.
The changes statement reads entries at or after the cursor transaction.
One snapshot supplies xmin, xmax, and the visibility test.
It includes entries below xmin and visible entries below xmax.
Rows below xmin page first, and visible rows at or above xmin fill the remaining page space.
A page that carries any such row completes the pass and leaves its next cursor at xmin without an id.
`create_history_table` creates an index on `transaction_id` when the generated migration runs.
The generation database creates the history tables before statement description, as [running tests](../operations/running-tests.md#application-generation-and-sqlx) describes.

### Retention task

A declared `"P<n>D"` retention is a minimum keep window.
It promises nothing about removal time, backups, holds, or erasure.
The [control maintenance loop](control.md) runs [pruning](../../crates/env/src/prune_record_history.rs) in each active project database on a 60-second timer.
It gives pruning five seconds per database and logs failures before it continues to the next project.
It reserves up to two seconds for write log expiry before it prunes history.

The next pass starts after the last history table it finished.
If the first table fails, the next pass starts after that table.
Control keeps the position in memory and clears it at the end of the list.

The task reuses the project connection as `wamn_platform_login`, which inherits the `wamn_platform` role.
The task reads retention from the first `wamn_record_history_log` trigger argument in `pg_trigger`.
It skips an `unlimited` relation.
Each transaction prunes one batch of entries and binds `wamn:audit-retention` as the actor and the operation.
The transaction takes the audit retention advisory lock before it reads `pg_trigger`.
Package apply holds the same lock while SQLx runs generated history changes, so a retention change waits for a running delete.

The cutoff is `transaction_timestamp()` less n days, in UTC.
The task deletes an entry older than the cutoff only when no earlier entry of the same row is at or after the cutoff.
It selects one batch per table in each round and takes the oldest positions first for each row.
It removes a prefix of each row's history and writes no marker in the history table.
In the same statement, it raises the row of the history table in `wamn_history.pruning_watermark` to the highest transaction id that it removed.
A changes request uses that watermark to detect an expired cursor.

`wamn_platform` has schema `USAGE` and `SELECT` and `DELETE` on history tables.
The role can update the pruning watermark and set a transaction caller.
Separate transactions delete expired [write log](#the-write-log) claims in batches, oldest first.
They use the same advisory lock before they look up the table.
They also delete expired claims with an unknown outcome.

### Integration state

The [integration base](../../packages/integrations/wamn_integration/README.md) owns `setting` and `log` in the `wamn_integration` schema.
Its private operations own their SQL and generated application grants.
An integration composes those operations and keeps domain records in the consumer application.
The [REST connector](../../packages/integrations/rest_connector/README.md) calls the consumer's registered `item.record` command through a pinned workflow dependency.
The connector component contains the integration base but not the consumer, so its [runtime schema](#schema-ownership) is `wamn_integration`.

Its schedule runs as the `workflow` user, and the workflow's execution role needs the consumer command permission.
Its event workflow reads consumer item inserts and records each delivered item in the base log.
Only the consumer schema requires CDC capture.

### Actors

The caller of a transaction is five settings: `wamn.principal_id`, `wamn.role`, `wamn.app`, `wamn.operation` and `wamn.runner`.
Every service sets them with `set_config(name, value, true)` in the system database and in every project database. PostgreSQL drops them when the transaction ends.
The host sets them in the begin batch, right after `BEGIN`. The batch writes no row and takes no transaction id.
A setting that was never set and a setting whose transaction ended both mean no caller.
The SECURITY DEFINER function `wamn_authority.current_identity()` returns the settings as the composite type `platform.tx_identity`, which keeps the name of the caller table it replaces.
An absent operation or runner is an empty setting, which the function reads as NULL.
The principal can name a user, a service, a platform component, or a workflow run's principal.
Its accessors expose the principal, role, and application. Policies call them through `(SELECT ...)` and refuse a missing caller.
A read operation uses `REPEATABLE READ`, and the host sets the transaction to `READ ONLY` before the statement that sets the caller takes its snapshot.
The host keeps `search_path` and `statement_timeout` local to the transaction.
The host sets `client_connection_check_interval` to one second for guest transactions.
When the deployed component enables `written_join_order`, the same setup statement sets `join_collapse_limit` and `from_collapse_limit` to one.
PostgreSQL drops both transaction-local settings at commit or rollback.
The default uses the server's settings. [Package manifest](../operations/building.md#written-join-order)
If a guest disables both this check and `statement_timeout`, its query can keep running until PostgreSQL detects the disconnect.

A shared map holds one pool per project and login.
For both authority classes, checkout pings a connection only after more than one second idle in the pool.
If the ping fails, SQLx closes the connection and opens a replacement.
If a dead connection is still within the one-second idle time, checkout returns it and the first statement fails without a retry.

The actor is the `platform."user"` id of the executing principal, never the credential.
The [execution page](execution.md#native-dispatch) lists the principal that the host binds for each type of delivery.
A writer outside the host sets its caller in its own transaction.
Migrations set no caller. A login with no caller uses the protected `platform.login_principal` lookup. With no caller and no lookup row, the row rules refuse.
The migration and build verification logins map to `ApplyPackage`. The system database owner `wamn_system` maps to `Provisioning`.
An arbitrary installer login receives no fallback identity.
The platform owner owns this lookup. Application logins have no privileges on it.
Provisioning binds `wamn:provisioning`.
apply-package binds `wamn:apply-package` for package writes and operation grants.
The retention task binds `wamn:audit-retention`.
The caller of a platform component also sets `operation` to the same `wamn:<component>` name.
Administrative SQL must bind the operator's user row, and test fixtures must bind a provisioned test principal.
Administrative SQL and test fixtures also bind `(wamn_authority.current_identity()).operation` as `admin:<kebab-purpose>`, including a transaction that only deletes rows.

`platform."user".type` is `user`, `service`, or `platform`, and it has no default.
Users have `user` rows, stations and integrations have `service` rows, and platform components have `platform` rows.
The type does not change how a principal authenticates.
A `platform` row carries its `wamn:<component>` name in `display_name`.
The SQL function `wamn_authority.platform_principal` defines its ID.
Its email is `<component>@<platform-domain>`.
The `user_platform_principal_check` constraint pins each name and id pair, and it refuses a `wamn:` name on another type.
`wamn_app` has only `SELECT` on `platform."user"`.
The database is the org boundary, so `platform."user"` has no `project_id`, no row policy, and no project key index. Its key is `id`.
Only active rows must have unique email addresses.
A new invitation never reuses an old user row.
After a system restore, control first disables the old row for the same email address.
It then adds the new user. The old row keeps its ID, email address and history.

The [platform principal owner](../../crates/env/src/env_fill.rs) renders the platform rows of a project database.
It refuses a platform domain that is not a valid domain name.
Its SQL binds `wamn:provisioning` first, so the `wamn:provisioning` row stamps itself.
The development environment, the verification world, and the Rust identity journey apply that SQL.

Environment apply inserts missing number sequence rows in a transaction under `wamn:provisioning`. Each insert adds a history entry. [Counters](#counters)

The stamped relations in the [first project migration](../../deploy/sql/project/0001_initial.sql) carry four `NOT NULL` stamp columns and a `wamn_record_history_stamp` trigger.
The account relations are `user`, `role`, `user_role`, `permission`, `pat`, and `env`.
The configuration relations are `file`, `number_sequence`, and the backing table `platform.number_counter_state`.
`env` holds at most one row. The host reads its boolean `active` flag. No row means active.
A connection selects a published integration type and an authentication scheme for one project environment.
An external system identifies the external account that records come from.
Each relation except `number_counter` also has a `wamn_record_history_log` trigger with the retention `unlimited`, and a history table.
`number_counter` has no history table, because one entry per counter advance doubles the writes of every create.
The database separates environments. The platform account and configuration tables and their history tables have no `project_id`, row policy, or project key index.
`role` keys on `name`. `user_role` keys on `(user_id, role_name)`, and `permission` keys on `(role_name, permission)`.
`role.active` controls whether its assignments and permissions grant authority. Deactivation keeps both sets of rows.
Their foreign keys reference one column. `platform.pat` uses `id` as its primary key, stores a unique `prefix`, and stores the token `hash`.
`env` uses a boolean `id` primary key constrained to `true`. Its default is `true`, so it holds at most one status row.
No status row means active. The application login reads that row from its selected environment database.
History keys contain no `project_id`. Environment history uses the key `{"id": true}`.
The system registry stores placement as separate `org`, `env`, and `project` columns.
The `env` column in `catalog.workflow` and `wamn_run.run` stores the short name, such as `dev`.
Target JSON, catalog identities, run keys, and manifest targets use `project_env_key`.
Event fields and workload identity use `project_env_key`. Credential hashes frame that name.
The `ingress` component's workload configuration carries `wamn.project_env_key`.
The event subject keeps its separate organization, project, and short environment tokens.
Auth cache keys include the environment key, so separate environments keep separate cached facts.
`wamn_app` can use the `platform` schema and read `user`, `role`, `user_role`, `permission`, `env`, and the platform configuration tables.
It can run the number functions, `platform.set_pattern` and the [write log](#the-write-log) functions. It has no privilege on `platform.write_log` and no grant on `platform.pat`.
`platform.bump_counter(sequence, counter, key)` is `SECURITY DEFINER`.
It refuses a sequence outside the bound application with `undefined_object`.
It advances a PostgreSQL sequence or updates a row-backed counter. [Counters](#counters)
`platform.next_number` calls the counter functions inside the statement that takes the number.
`platform.assign_counter(sequence, counter, key)` is `SECURITY DEFINER` and requires a sequence from the bound application.
It gives a `per=` counter one value for each key under a transaction advisory lock.
It refuses the `''` key with `invalid_parameter_value`.
`platform.set_counter(sequence, counter, key, value)` is `SECURITY DEFINER` and checks the application and operation in the caller settings of the transaction.
It refuses a value below 1 with `invalid_parameter_value`.
`platform.set_pattern` is `SECURITY DEFINER` and stores the parts and counter names from the host's parsed pattern.
It checks the application and operation in the same order.
Both functions refuse a missing sequence with SQLSTATE `42501`.
Both functions compare the operation name without its version suffix.
The `wamn_platform` role holds project administration grants. History triggers record changes to the base tables. [Project grants](../../deploy/sql/project-platform-grants.sql)
For role commands, control uses the `wamn_platform` login with `SELECT`, `INSERT` and `UPDATE` grants on `role`. The next authorization read sees changes to role activity.
Identity password login reads active org membership in the system database and needs no project role reader.
The retention task skips these history tables because their retention is `unlimited`.
Foreign keys refuse deletion of a referenced user or role. Explicit grant revocations record the actor and operation in history.
The `platform.pat` history includes the prefix and omits the hash.
`platform.write_log` and `platform.user_authority_version` have no history stamps or triggers.
The rows that the work writes carry the actor. [The write log](#the-write-log)

The run plane stamps `run_queue`.
The three effect tables still have no production append writer.
Their stamps apply to administrative writes and future writers that bind an actor.

### Catalog stamps

The project catalog stamps `catalog.package` rows and keeps their row history.
`catalog.connection_requirement` stores each package's declared names, interfaces, and modes and keeps row history.
The project database owns immutable `platform.connection_generation` rows with parameters and credential IDs.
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

File stores use Google Cloud Storage (GCS) or S3.
The authentication type of a `gcs` connection selects the Google account:

| Authentication type | Account | Credential |
| --- | --- | --- |
| `none` | The pod identity of the host | None. The platform refuses a credential. |
| `google_service_account` | A service account of the client | `client_email`, `private_key_id` and `private_key`, and no other field |

If a `google_service_account` connection has no usable credential, the call fails. The host never uses its own account instead.
Each mutation requires a write binding. Native host code transfers bytes, and guest operations carry only `file_id`.
No file byte transfer changes WIT.

Uploads stream to `<env>/_wamn_files/staging/<uuid>` under the binding prefix.
The host commits metadata, copies staging to `<env>/_wamn_files/live/<uuid>`, and deletes staging.
Reads repair a missing live object from staging.
If PostgreSQL confirms that the metadata insert rolled back, the host deletes the staged object.
If the commit result is unknown, the host keeps staging so reads can recover the file.
If object deletion fails after the metadata deletion commits, the host logs the failure and the bytes can remain.
Unlinked metadata and live objects never expire by age alone.
Raw blobstore operations reserve the `_wamn_files` path segment anywhere in the bucket.
List and clear apply only to author objects.

The app HTTP Service carries file transfers.
Web translates `/<project>/<app>/api/files` and its child paths to the host path `/api/<app>/files`.
The same Service handles [screen updates](../operations/screen-updates.md) under the separate `updates` path.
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
With `none`, GCS signs through IAM `signBlob` with the pod identity and stores no signing key.
With `google_service_account`, the host signs with the private key of the client and makes no call to Google.
The host reads the S3 credential and the Google key through the `wamn-connection` reader.
The reader reads the encrypted value from the project database and decrypts it outside the transaction.
The credential ID binds the value to its record during encryption and decryption.
Reads and deletes use the bucket and prefix of the recorded generation.

Public exposure requires the optional `cdn_host` store parameter.
The host copies bytes to `<env>/public/_wamn_files/live/<uuid>` under the binding prefix and stores `url`.
Public copies carry the upload’s `Content-Type`, `Content-Disposition: attachment`, and `Cache-Control: max-age=3600`.
Unexpose deletes the origin object at once and clears the URL, without a cache purge.
Repeat expose requests copy the bytes again and keep the stored URL.
Repeat unexpose requests delete the public copy if it exists.

If an object delete fails after the row deletion commits, the host logs the object key and does not retry.

- `file` is the only file table. An image is a file with an image media type. `connection_id` names the store. Each row pins its app and connection. Reads and deletes use the active generation's bucket and prefix. The application links `file_id` from its own table (which record, which purpose). No generic attachment-by-(table, id) table.

- `POST /api/<app>/files` streams bytes to the named store, commits the file row, and returns `file_id`. The application operation then carries `file_id` as a reference. No transaction waits on the store. A store connection uses an `s3` or `gcs` integration. The package declares it, and `env.yaml` binds it by name with `mode = write`.

- `exposure` is per file: `app` (default; the session holds `file.get` on the owning application, at `/<project>/<app>/api/files/<id>`), `private` (only an operation that returns a short-lived signed url; so the roles holding that operation), `public` (anyone with the link, no login). `url` is stored only for `public`, so old links survive a CDN change. Another application never serves the row.

### Platform SQL migrations

The system and project databases have separate numbered SQL sequences. [System SQL](../../deploy/sql/system/), [Project SQL](../../deploy/sql/project/)
SQLx creates a history table that records installed versions and checksums in each database.

| Database | History table |
| --- | --- |
| System | `wamn_history.migration_69188a4ff81578b6af7d07f4d41774713796d810` |
| Project | `wamn_history.migration_f4c981355f757fa60b4ccb7578c0c5c2175c6b6e` |

Each installer holds a session advisory lock across these steps. A session advisory lock starts and ends on one database connection.

1. For the system database, `postgres` makes sure that the required roles exist. Setup then switches to `wamn_system` to install the history helpers, apply the migrations, and apply the system grants. It restores `postgres` to revoke `CONNECT` from `PUBLIC` on other databases. For a project database, setup uses `wamn_migration` for all four steps.
2. Run `record-history.sql` and its caller function grants. Run `record-history-app-grants.sql` next.
3. Apply the pending numbered files for the database.
4. For a project, the installer updates counter storage and applies `project-grants.sql` in one transaction. [Project grants](../../deploy/sql/project-grants.sql)
   For both databases, run `definer-privileges.sql` and apply the grants and revokes for that database as the migration owner.
   The system installer then restores the administrator role and revokes `CONNECT` from `PUBLIC` on other databases.

System provisioning takes the `wamn_role_bootstrap` lock and uses `wamn_system` for schema work.
Project setup uses the project migration login and the same per-database lock as application migrations.
Each environment apply runs the project sequence before application migrations.
Numbered files define and seed database objects.
For a platform schema change, add a new numbered file. Keep applied files intact.
Revoke `PUBLIC` access to each new function in the same migration file, right after its definition.
Run every migration that creates a function inside a transaction.
A migration must never commit privileges wider than those it is meant to leave in place.
Keep a revoke in the migration if it undoes a grant that the migration makes directly or through the history helper.
Put only grants and revokes for named roles in the step 4 grant files.
The installers run these files on every apply, even when no numbered file is pending.

### System database

The system PostgreSQL connection budget is fixed at 320.
Each endpoint runs one PgBouncer pod with one database instance and two pods with three or more instances.
The caps for connections to `wamn_system` default to 50 for control transactions, 80 for worker sessions, and 20 for worker transactions.
The chart keeps their combined cap at or below 150. Each endpoint can also open up to 20 connections to `postgres` for password lookup.
Each cap covers the whole endpoint. The chart divides it equally between pods, rounds down and rejects a per-pod limit below one.

PgBouncer queues clients until it can assign a server connection or the login or query times out. An unused connection closes after five seconds so another login can open one. The chart defaults to a 120-second wait for control and 900 seconds for workers. A client can set a shorter deadline.

Identity connects directly with its certificate. Each replica can use eight pooled connections for password routes and event writes, and eight direct connections for workload routes. An invitation holds its workload permit until its delivery writes finish, even if the HTTP request times out. Each replica also keeps one dedicated connection for JWKS and health, and can open one maintenance connection for rotation or pruning. The fixed budget leaves room for identity during rollout, install Jobs, CNPG, and reserved PostgreSQL connections.

These system database paths pin a backend across statements or transactions.

| File and symbol | Session state |
| --- | --- |
| `crates/env/src/registry/lifecycle_lock.rs` | The worker calls `LifecycleLock::open`. The session uses an advisory lock and `idle_session_timeout` during lifecycle operations. |
| `crates/platform-install/src/platform_database.rs` — `lock_org_login` | The org SQL Job holds a session advisory lock across role changes and Secret writes in `provision_org::provision`. |
| `crates/identity/src/identity/session_keys.rs` — `rotate_session_keys` | Direct maintenance session serializes scheduled signing-key rotation with a session advisory lock. |
| `crates/identity/src/identity/nats_store.rs`, `with_env_lock` | Identity publishes the NATS environment account after commit. It holds a session advisory lock through publication. |

Control's serialized writer, the worker's environment mapping read, its final settings write, and its outcome journal use transaction poolers. Transaction-local settings and transaction advisory locks stay within the owning transaction. The install Job runs system migrations and sets up password lookup with its direct administrator certificate.

Within its project database transaction, a connection write tries the env lock shared with deploy and deactivation and returns `deployment_in_progress` if busy.

The worker takes the lifecycle lock in `lifecycle.rs::configure`, `delete.rs::deactivate`, and `worker.rs::execute`. The project operation Job uses the locked session for its lifecycle SQL. It holds the lock until it records the outcome.
Environment fill reads system authority through the transaction Pooler so the lifecycle lock session can send its heartbeat.

The control Pooler closes the connection of a client that is idle in a transaction for 30 seconds. This releases the org lock of a lost control pod.
Identity and control test an idle connection for at most one second before they use it. If the test fails, they close it and open a new one.

The vendored CloudNativePG chart 0.29.2 exposes the Pooler mode and PgBouncer parameters. WAMN pins the operator to 1.30.3. The operator defaults to PgBouncer 1.26.1. The transaction endpoints track named prepared statements so SQLx 0.9.0 can use them across server connections (`sqlx-postgres/src/connection/executor.rs`). [CloudNativePG Pooler options](https://github.com/cloudnative-pg/cloudnative-pg/blob/v1.30.3/docs/src/connection_pooling.md), [operator image defaults](https://github.com/cloudnative-pg/cloudnative-pg/blob/v1.30.3/pkg/versions/versions.go), [PgBouncer 1.26.1 parameters](https://github.com/pgbouncer/pgbouncer/blob/pgbouncer_1_26_1/doc/config.md)

The system database owns the integration catalog, `registry.integration_type` and `registry.integration_type_version`.
It also owns `registry.target`, the deployment target identities.
The first system migration creates these tables.
The catalog seeds `http`, `gcs`, and `s3`, each with `runtime_type = host` and `local_only = false`.
It seeds `modbus` with `runtime_type = wasm` and `local_only = true`.
The target table stores `id`, unique `name`, `type` (`local` or `cloud`), and `active`.
It seeds one active target named `cloud`. Repeated schema upgrades create no additional seeds.
These catalog and target tables exist only in the system database and grant no application access.
An environment stores its target identity on first apply. The target cannot change. `target_application` and the target platform connection remain separate work.
Provisioning records the unique Kubernetes namespace in `registry.env.namespace`.
It initializes the budgets and container defaults in `registry.env_quota` in the same transaction.
The environment boundary chart renders the worker's basic-auth Secret with its fixed username.
On kind, a second Job in `platform` creates or repairs the worker login if the login or either Secret key is missing after Helm runs.
The Job's Role grants `get` and `patch` on `wamn-apply-db` only. The Job reads the key names and publishes only the password after commit.
The operator command reads the public quota from the Job result and applies the remaining Kubernetes objects.
`registry.login_org()` and `registry.login_env()` resolve the worker's coordinates from its authenticated login.
Row policies restrict environment data to that worker's environment. Control still spans its org's environments.
Only provisioning can add a mapping. Environment apply requires an existing mapping.
Control creates `registry.project` rows through `project.create`. The apply role reads project definitions and writes project deployments.
The control role reads `identity.principal`. The identity issuer creates and updates principal rows.
The apply role deletes project environment memberships on deactivation. Control inserts the memberships.
The apply role can update `identity.org_membership.active` to lock membership rows in `identity::org::lock_org_memberships`.
Identity uses this mapping after Kubernetes TokenReview to authorize NATS credentials.
It records revocable public keys in `identity.nats_user`, including shared host user keys.
Account publication runs after its database transaction commits.

The rollout skips an environment only if both stored digests are current and the environment has active projects with applied settings.
`registry.env.applied_bundle_digest` must be equal to the current `appChart` digest.
`registry.env.applied_inputs_digest` must be equal to the SHA-256 of the `wamn-org-inputs` data, written as JSON with sorted keys.
A platform upgrade or a changed platform value changes a current digest. The rollout then refreshes environments that have an older digest and applied project settings.
The environment apply role can update these columns under the existing environment row policy.
The two digests are always set and cleared together.
At the start of `wamn env create`, the record Job clears both digests.
For `env.configure`, the env worker clears both digests in the project reservation transaction. For `project_env.deactivate`, it clears them after it takes the environment lock.
Only `env.refresh` on an active environment sets the digests. It records both digests and the success event in the same transaction.
Each column accepts `sha256:` followed by 64 lowercase hexadecimal digits.
The environment history trigger includes the columns in its JSON row images.

Each row in `identity.project_role` grants `project-admin` in one project environment.
The primary key is `(principal_id, org, env, project, role)`.
The foreign key `(org, env, project)` references `registry.project_env`.
The trigger `identity.require_active_project_env` requires an active deployment for a new grant.
The `login_org` policy applies the same limits as on `identity.project_env_membership`.
It limits control and apply logins to their org. It also limits each `wamn_apply_env_` login to its environment.
Inserts and updates require a caller identity.

`wamn_control` can read, insert, update and delete grants. `wamn_apply` can read and delete them.
`wamn_system_reader` can read the rows. `wamn_identity_issuer` can read the five key columns.
The functions `identity.user_project_admin`, `identity.project_admin_grant` and `identity.is_project_admin` take the principal, org, environment and project in that order.

Deactivation keeps the grants so that project admins can check `env.operation_status` and read retained logs through `log.read`.
When provisioning reactivates a deployment, it first deletes that deployment's grants in the same transaction.
Applying an active deployment again keeps its grants.

The system database (`wamn_system`) stamps its identity authority relations.
These relations are `identity.principal`, `identity.org_membership`, `identity.org_role`, `identity.project_role`, and `identity.project_env_membership`.
Each relation carries the four stamp columns as `NOT NULL` with no default, and a static `wamn_record_history_stamp` trigger.
The full system schema also stamps `registry.meta`, `registry.org`, `registry.env`, `registry.env_quota`, `registry.project`, `registry.project_env`, and `registry.capture_gap`.
It stamps `identity.session_key`, `identity.session_signing_state`, and `identity.password_attempt` too.
The system operations tables carry no stamps. The append-only `provisioning.platform_event` journal records each lifecycle event with its own timestamp, caller, and command ID.
In the system database, the actor is an `identity.principal` id.
Registry rows, including app connection bindings, keep unlimited history.
Foreign keys restrict parent deletion where the product has no row-delete path.
Password login expiry can delete renewal credentials by cascade.
Project data deletion removes the reader registration before it removes the replication slot. PostgreSQL also deletes the associated capture gaps by cascade.
The system logs changes to the identity authority relations listed above and to `identity.password_credential`.
The password credential history omits the password hash.
History keeps the actor, operation, and row changes. A control route binds its sealed operation id.

`identity.principal.type` is `user` or `platform`.
A `platform` row carries its `wamn:<component>` name in `subject` and `display_name`.
The SQL function `wamn_authority.platform_principal` defines its ID.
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

The read is one flat `bounded_list` over the history table of one relation:

- Typed key inputs build `row_key` with `jsonb_build_object`, because the client refuses a JSON input.
- The inputs `after_position` and `limit` select one page in ascending position order.
- An authored `LIMIT` caps the `limit` input.
- Each result row carries one entry, the current row image, and the head position of the row. No field is nullable.
- `before`, `after`, and the current row are text fields that hold JSONB text, so the host and the client keep their spelling.
- The current row comes from `wamn_history.row_image` with the alias of the relation, or from the declared columns on a relation that an overlay extends. A deleted row has the current image `{}`.
- A row with no retained entries returns an empty page.

An overlay can add columns to a shared relation, and the images of the log carry them.
A history read on such a relation can limit the current row to the columns that it declares.

- Its SQL builds the current row with `jsonb_build_object` from the declared columns, so the read needs no grant on an overlay column.
- `wamn_history.timestamptz_image` formats each `timestamptz` column as `wamn_history.row_image` formats it. `record-history-app-grants.sql` grants `EXECUTE` on it to `wamn_app`.

An overlay history read uses the same rule with its own columns.

The compiler uses `pg_query` to read PostgreSQL syntax.
A whole-row reference reads every column of its relation.

If the oldest retained entry of a row is its insert, its history is complete.
Concurrent changes can commit in a different order from their transaction timestamps.
An intermediate state inside one transaction was never visible to another caller.

### Limits

Stamps and log entries are correct for writes through the supported platform paths.
On those paths, the triggers exist and every writer binds its executing principal and its operation.
App deployment creates the `platform.number_sequence` row of each sequence that the packages declare, as [Numbering](#numbering) describes.
`wamn env apply` runs the project migrations and writes the project platform rows.
It writes or reactivates a user row for each eligible user with project environment membership or inherited administration.
When the user loses access to that project environment, projection disables the retained row and removes its role assignments.
`write_project_authority` checks the org grant and the project grant for that environment to set or remove the user's `admin` assignment in `platform.user_role`.
The system keeps the authority version for each principal and org after grants are removed.
The project database records the applied version even when the user has no project row.
The identity owner creates that user in `identity.principal`.
One email address names one principal for the whole platform.
A user who works in two organizations holds one principal and two memberships.
A user row carries the email of that user from `identity.principal`.
When an admin grant changes, control runs the same projection with the administration login bound to the caller and the route's sealed operation id.
Control also runs the projection periodically under the provisioning identity.
Control writes roles, permissions and role assignments through its [role routes](execution.md#host-run-routes). It binds the caller and operation ID in the project transaction.
The bootstrap invitation writes system membership. The environment lifecycle projects it when the application database is initialized.
A session requires an active `platform."user"` row in the project environment.
The caller sees `permission-denied`.
The host reads the user row and active roles when it resolves the session's grants. [Auth memory](execution.md#auth-memory)
Administrative SQL still controls its own attribution.

A very large `"P<n>D"` day count ends the current pruning pass.
If that relation fails as the first table in a pass, the next pass starts after it.

The compiler checks statement value shapes against the migrated build database.
Runtime privileges remain the database's responsibility.

## Event capture

The worker creates an empty PostgreSQL publication as `wamn_cdc`. CloudNativePG manages membership only while the table list contains tables.
The owning package sets capture when it declares a model. It can set `cdc = "excluded"` to omit the table.
WAMN refuses a later change before it runs any package migration.
If a package removes a model and drops its table, WAMN treats a later declaration as a new model.
A package cannot exclude a table that the project still publishes.
The publication omits record history, internal relations, platform tables and TRUNCATE operations.
Data change workflows and handlers cannot use a model that its source package excludes.

After the model maps commit and before publication, deploy installs `wamn_event_transaction` on each captured table that lacks it.
It removes the trigger when the table leaves capture.
The trigger checks `wamn.transaction_sent` before each INSERT, UPDATE or DELETE statement.
A host write skips the trigger function. Otherwise the function reads `wamn_authority.current_principal_id()` and `wamn_authority.current_app()`.
It refuses a missing user with SQLSTATE `55000`, `actor-required`.
It emits one transactional `wamn.transaction` message at depth zero, omits an empty app and sets the same transaction-local setting.

Each package commits its relation maps and reader grants with its installed digest.
WAMN updates the publication once for all committed packages, even if a later package fails.
Each published table must be permanent and have a primary key and [DEFAULT or FULL replica identity](../application-schema-changes.md#capture-previous-values).
WAMN refuses a table with a parent, which is a partition or an inherited table, because a write through the parent does not fire the event trigger of the child.
Removing a model or package leaves its published table in capture until a migration drops the table.
Project apply and refresh rebuild the table list from installed package manifests. An empty list keeps the publication, position and reader.

## Model versions

A model version uses PostgreSQL's current WAL position, the position in its write-ahead log.
The host reads `pg_current_wal_lsn()::text` in a short read-only transaction before the operation transaction begins.
PostgreSQL executes both transactions in one simple query message. It takes the operation snapshot at the caller insert.
The route uses the position, release digest, and declared relations to calculate the weak ETag.
Committed writes from every host advance the WAL position without a counter row or a table-level lock.
Unrelated WAL activity can invalidate a tag even when the queried rows stay the same.
The position belongs to the database server.
PostgreSQL can write the commit record before readers see the new rows, so two reads at the same WAL position can return different rows.

The WAL lookup uses the callable-HTTP connection and needs no application-table grant.
The list uses the position saved at setup, as [execution](execution.md) describes.
If PostgreSQL cannot return the position, the setup batch fails.
Fresh databases install none of these objects. The compiler emits record history triggers as immutable migrations.

## Canonical values and SQL names

`wamn-digest` owns canonical JSON bytes and SHA-256 identities.
`wamn-scalar` owns number and timestamp text formats and the SQL type enum.
Scalar formats serve SQL input and cursor parsing. Request hashes preserve the supplied spelling.
A generated update compares each supplied field with its current value as PostgreSQL text.
A numeric scale-only change, such as `1.0` to `1.00`, is therefore a change that increases the revision.

Keyset pagination uses `id` as the total-order tie-breaker in the primary sort direction.
Descending order reverses the compound order.
Cursor timestamps use UTC with exactly six fractional digits.
Years outside the RFC 3339 range carry a sign, as in `+10000-01-01T00:00:00.000000Z`.
Cursor numerics preserve their PostgreSQL scale. They also carry `NaN`, `Infinity`, and `-Infinity`.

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

The control service administers connections in the project database with the `wamn_platform` role.
The database owner owns each `SECURITY DEFINER` function. The system database owner is `wamn_system`. The project database owner is `wamn_migration`.
Each function pins `search_path` to `pg_catalog`.
The required roles receive execute grants. `PUBLIC` has no execute grant.
Control logins can read hierarchy rows and write their declared identity and lifecycle fields. Postgres row security limits these operations to the authenticated login's org.

### Application connection bindings

The system database stores each application's aliases and their connection names in `registry.env_app_connection`.
During deployment, the worker resolves those names against active `platform.connection` records in the project database.

### Record provenance

An imported application record carries `external_system_id` and `external_id`.
The first column references `platform.external_system.id`. The pair has a unique constraint.
These columns identify the source system and its record, independently of the connection that imported it.
The REST consumer fixture records this pair alongside its local key and name.

Package verification supplies an empty relation with the public provenance key.
It reads no registry. Introspection permits references to the public keys of `platform.external_system`, `platform.file`, and `platform."user"`.
Package migration grants schema access and REFERENCES only while the owner creates this foreign key, then removes those temporary grants.

Database connection configuration contains no password. One native basic-auth Secret stores each role's username and password. SQLx resolves that Secret and the cluster CA in the login’s namespace. Operator connections also require verified TLS.
