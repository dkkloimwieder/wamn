# Naming

A package is the unit of ownership, versioning, and compatibility.
Its source identifier determines its application home, `packages/apps/<exact-package-id>/`.
Package and model names have no singular naming rule.
Module and domain names organize implementation inside that package.
They do not create separate package versions or authority.

## Source and wire identifiers

WAMN-owned source identifiers use `snake_case` where their language or wire contract requires it.
Generated language types use the language's naming convention.
Third-party protocol fields retain their required spelling.
Package names use `[a-z][a-z0-9]*(_[a-z0-9]+)*` and exclude the [reserved package IDs](#reserved-names).
`wamn_package::PackageName` owns this rule. Storage keeps underscores.
WIT operation exports replace them with hyphens.

Application names use the [registry coordinate syntax](#environment-names).
The package directory uses the package name. For example, deploy `packages/fixtures/platform_fixture` as `platform-fixture`.

Captured database events name their package in the `package_id` JSON field.
Run records and trace fields also keep their published wire spelling.

Authored declaration names use `wamn_package::manifest::source_name::SourceName`.
A name starts with a lowercase ASCII letter and contains lowercase letters, digits, and isolated underscores.
It cannot end with an underscore.
`wamn_package::canonical_name::CanonicalName` owns component, port, parameter, graph, node, and attachment names in compiled facts.
It refuses empty names, NUL bytes, and surrounding whitespace.

These types parse at input boundaries and serialize as strings.
SQL reads use the same constructors, so invalid stored names are refused.

Persisted identifiers and generated artifact names retain their declared contracts.
Native Rust prose and private names do not redefine those contracts.

Local operations use these forms:

```text
<data_model>.<crud_action>
<domain>.<custom_action>
```

The generated CRUD actions are `get`, `query`, `create`, `update`, and `delete`.
Custom actions use the names that the package declares.
A model declares which generated actions it exposes.

## Operation identity

One token names an operation's export, dispatch selection, and authorization:

```text
<package-id-kebab>:<module-kebab>/<action-kebab>@<package-version>
```

Source underscores become single hyphens in this external spelling.
For `platform_fixture`, `widget.get` at `2.2.0` becomes `platform-fixture:widget/get@2.2.0`.
The package version is the only operation-version coordinate.
It is authored once, in `wamn.k`, and an authored publication file names the token without it, as [operation references](data-access.md#operation-references) states.

The token keys the component's operation declaration and names its exported handler instance.
The `registered-operation` field repeats that exact token for authorization.
Admission refuses a different repeated value.
There is no separate alias between the dispatch identity and the permission identity.

The [component contract](components.md) defines grouping and dependency declarations.
[Data access](data-access.md#canonical-values-and-sql-names) owns SQL names, canonical values, and pagination order.

## Reserved names

The platform reserves four column names: `created_at`, `created_by`, `updated_at`, and `updated_by`.
A model column with one of these names carries record history, and the model selects it in `audit_log`.
A column with another meaning takes another name.
[Data access](data-access.md#record-history) owns the declaration and the stamp rules.

The platform reserves the relation name suffix `_history`.
The history table of a logged relation is `<relation>_history`.
Generation refuses a model table or an internal relation whose name ends with `_history`.
apply-package refuses a migration that creates such a table.
[Data access](data-access.md#history-tables-and-the-log-trigger) owns the history table rules.

The platform reserves three package IDs for its own use.
The package-name constructor refuses all three.

- `wamn` for the platform namespace.
- `wamn_control` for native control routes.
- `wamn_workflow` for workflow references.

The platform reserves the principal namespace `wamn:`.
A platform component writes under the `platform."user"` row named `wamn:<component>`.
The component is kebab-case and carries no action and no version.
The row names the component, never the invocation.
The closed component list is `provisioning`, `apply-package`, `executor`, and `audit-retention`.
A project or application cannot create a `wamn:` name.

Every environment also holds one `service` user named `workflow`, which runs workflows.
Its name is not in the `wamn:` namespace, and the platform grants it no role.
Admins grant it roles like any user.

The SQL function `wamn_authority.platform_principal` defines the fixed IDs of platform principals and the `workflow` user.
Rust passes a platform principal name to PostgreSQL when it binds a transaction.

## Principal IDs and database logins

`wamn-identity-protocol` owns `PrincipalId` and `LoginName`.
A principal ID uses lowercase UUID text with hyphens on HTTP and WIT interfaces.
The parser refuses uppercase text and other UUID spellings.
Rust carries the UUID inside `PrincipalId`. SQLx reads and writes it as PostgreSQL `uuid`.
This includes PAT principals and workflow actors. The `wamn.principal_id` caller setting holds the same UUID text.

`LoginName` preserves the exact PostgreSQL login name.
A name contains 1 to 63 bytes and no NUL byte.
Rust carries this type through credential configuration and login derivation.
SQLx reads and writes it as text. `platform.login_principal` keeps its login-to-principal mapping.

## Environment names

`wamn_registry` owns the `OrgId`, `EnvName`, `ProjectId`, `AppName`, and `DeviceName` types.
Each name is one URL-safe segment of 1 to 40 bytes.
Names contain lowercase ASCII letters, digits, and single hyphens.
Names start and end with a letter or digit.
Environment names exclude `mgmt` because the org uses that hostname for management.
Org and project IDs also refuse `wamn` and the `wamn-` prefix.
Projects also reserve the whole names `api`, `password`, `oauth`, `assets`, `clients`, `platform-ui`, `healthz`, `invite`, `recover`, and `reset`.
For example, `api-v2` is a valid project name.
The system database enforces the project and application name rules.

`ProjectEnvKey` parses the combined deployment key and its shared name budget.
Internal calls carry these types. HTTP and WIT fields remain strings.

`wamn_registry::name` owns resource names, database names, NATS users, event subject prefixes, and host status labels.
Every derived project key orders its coordinates as `<org>--<env>--<project>`.
The Cluster name uses the project coordinate and its recorded generation. It is a DNS label of at most 50 characters.
Each project login Secret adds the login role to that identity and fits in 44 characters.
The PostgreSQL publication and replication slot include the generation.
`wamn_event::subject` builds `evt.<org>.<env>.<project>.<package>.<model>.<op>` using the model name in `entity`.
`wamn_event::topic_subject` builds `topic.<org>.<env>.<project>.<app>.<package>.<topic>`.
For a message from an edge device, `edge_<device>` takes the place of `<app>`. An app name cannot contain `_`, so the two never clash.
The project streams are `EVT_` and `TOPIC_` followed by `<length>_<value>` for the org, environment and project, joined by `_`.
The database name adds the prefix `wamn-db-` and the stored instance suffix.

Project deployment resources use `e-<slug>-<hash>`.
The hash covers `org/env/project`, so sibling projects keep separate resources.
An application release uses `r-<slug>-<hash>` and hashes `org/env/project/app`.
Both use at most 24 environment characters and 20 hex characters from SHA-256.
Names fit Helm's 53-character limit.
Application objects carry `org/env/project` in `wamn.env`. Shared host pods carry `org/env`.


The environment host name is `h-<slug>-<hash>`. The hash comes from `org/env`, without a project. The environment chart owns its ServiceAccount and project projection.

Application workloads select the shared environment host group. Each workload carries its own release digest and project deployment key in annotations. The `app` chart owns application workloads and route records. The `env` chart owns the host Deployment. Application releases do not set release labels or release arguments on the host.
