# Components

A component is compiled behavior with one digest, import set, and export set.
A package owns schema contributions, operations, SQL, and contracts.
A palette component supplies behavior for workflow graphs. The platform publishes its descriptor in the OCI manifest annotation `wamn.palette.descriptor`. The descriptor records the component's ports, parameters, connections, and byte digest. Palette calls use the host invocation entry and receive no public HTTP routes.
The sealed connection declaration names the node parameter that selects an application binding.
Blob nodes use `store_alias`. HTTP nodes use `requirement`.
The host reads that parameter from the pinned node configuration and checks the application's declaration and binding.
The platform owns the component. The workflow application owns the connection authority.
Components contain no deployment endpoint, database identity, or credential.

`wamn-digest::Digest` owns every complete SHA-256 identity.
It stores 32 bytes. JSON and database text use `sha256:` followed by 64 lowercase hex digits.
Readers parse this form once at the input boundary. Internal calls carry `Digest`.
OCI tags and object paths use its hex digits without the prefix.

`wamn-package` owns `RegisteredOperation` and `PackageVersion`.
The first stores a versioned package-qualified export. The second stores the authored package version.
Component facts carry these types. Their JSON fields stay strings.
`wamn-oci-reference` owns `OciTag`, which registry readers and publishers carry after parsing.

## Grouping and publication

Component byte admission lives in [`wamn-component-admission`](../../crates/component-admission/).
The crate uses `wamn-engine` and `wash-runtime` to inspect the bytes.
`wamn-release` checks package contracts and component declarations. It publishes the package and its dependencies through `wamn-oci`.
A package tag points to the latest published digest. Each digest identifies immutable content.
Dev publication keeps its first publication time.
An edge bundle uses a separate serving manifest.

The default is one component per package, exporting its declared operation set.
A different import or connection requirement can justify a separate component.
A heavy dependency that must stay out of the hot execution path can also justify separation.
CRUD, command, projection, and team labels do not justify separate artifacts by themselves.

Grouping is explicit in the operation's `component` declaration.
Component names are package-local `snake_case` identifiers.
An empty name refuses, and duplicate connection requirement sets refuse.
Package operations version together even when their implementations occupy separate components.

The compiler writes component declarations to the `deploy` section of `wamn.json`.
Each declaration carries inline input and output schemas from the compiled operation description.
Admission uses the package name and version from the enclosing document.
A component declaration records its operations, ports, effects, static SQL, and connection requirements.
Admission derives effects from the actual imports and compares the declared operation facts.
Admission matches each platform import row by its exact package and version.
The standard WASI rows admit `0.2.12` only. A different patch is refused.
The component's complete admitted facts remain separate from its compiled bytes.
Synchronous palette nodes export `wamn:node/handler`.
Asynchronous palette nodes export `wamn:node/async-handler@0.2.0`.
Application operations use their package interfaces and can await asynchronous host services.
The P3 HTTP shell separately exports `wasi:http/handler@0.3.0`.
Production component I/O uses native async calls for HTTP, PostgreSQL, typed operation invocation, and event settlement.
HTTP authentication and durable queue polling also use native async calls.

Pure transformations and reads of local metadata remain synchronous.
Transaction destruction closes unfinished connections without waiting for network I/O.
Explicit commit and rollback calls remain asynchronous and return clean connections to the pool.
The [host service rules](platform-services.md) govern imported authority, and [naming](naming.md) defines exported operation tokens.

The compiler uses the application model to generate WIT contracts, Rust bindings, and typed validation.
Update inputs distinguish an omitted field, explicit null, and a value.
The application still decides whether a field accepts null.
Every application operation exports typed `run`. The host converts HTTP JSON using that export's WIT type.
Admission refuses resource handles in this operation boundary because those handles belong to one store.

An overlay package pins each base component's bytes in `base_dependencies`.
The published deploy section also pins each base package's OCI digest.
The overlay build composes each pinned base whose operations the overlay imports into the overlay component, and admission refuses a composed base that the package does not pin under that digest.
A composed component also exports the interfaces of its members. The host routes only to declared operations.
Each component declares its external connections. Every operation of that component receives those connections through the invocation authority.
Each export keeps its permission, and the host begins its operation transaction ([data access](data-access.md#inputs-queries-and-transactions)).
Each member that imports `wamn:postgres/statements` gets its own outer import, named by its position: `sql-0`, `sql-1`.
Each import is labelled as an instance of the one statements interface, so policy admits it by that interface.
The composer emits a separate instance type for each import, so each member retains its resource ownership.
Every named SQL import borrows the same host operation transaction.
The descriptor and release carry no per-member SQL sets or SQL ownership digests.
The host executes the SQL text that each member supplies under the operation's database identity.
Base membership alone does not authorize an operation. The [execution rules](execution.md) test the entry's own grant.

Publication records each component's imports, exports, effects and connections in `wamn.json`.
It uses wasmCloud's stock `push_component` to push the `application/wasm` layer.
The OCI image digest identifies the image that the operator starts. The component byte digest identifies the Wasm layer.

### Edge bundle

In [edge bundle format 4](../../crates/edge-document/src/edge_bundle.rs), `edge-release.json` pins the serving manifest and `grants.json` by digest.
The manifest identifies each application component by digest. Its file is `<sha256>.wasm`.
The device runs routes directly. The bundle contains no ingress guest.


## Application HTTP invocation

The application workload starts the route guest separately from the package components.
The deploy values use the compiled routes and admitted exports of the package and its dependencies.
Deploy supplies the route table in the workload configuration under `wamn.http.routes`.
The table includes paths, methods, accepted credentials, read limits, cache rules and the top package digest.
Each route states whether its operation supports changes.
The host binds the table and matches each method and path exactly.
The route component calls `wamn:operation` with JSON.
The host calls the application's typed `run` export.
The two components use separate stores, so the application call does not re-enter the route component.
Generated typed exports validate input before calling an application override.
The host retains the WAL position with the read authority.

For public reads, deploy lists captured package and model pairs in each operation’s optional `read-models` array in `wamn.app`.
The list includes reads through composed bases and excludes platform tables.
Deploy omits the list if any other table lacks capture, dependencies are unknown, or no captured table remains.
The list covers declared SQL because the platform trusts package SQL.

Platform endpoints use native ingress handlers under `/wamn_control/`.
They keep their authentication, CSRF checks, operation grants and body limits.
Control runs no HTTP guest.
The CLI and the deploy worker refuse application imports of `wamn:operation` and application exports of `wasi:http/handler`.

## Guest build identity

`packages/Cargo.toml` owns guest membership and feature resolution.
The build tool selects guests from Cargo metadata and application declarations.
Each guest receives its own Cargo invocation.
The shared builder places every compiled local package below the build workspace in a source view.
It preserves each package's workspace inheritance.
Cargo hashes relative package paths there, so checkout paths do not change component bytes.
Combining unrelated guests can change dependency features and therefore compiled bytes.

Standard-library guests target `wasm32-wasip2`.
The build preserves their WASI imports, and admission applies the ordinary import policy.
The host supplies an empty application environment. Guest bytes are never rewritten.
Platform component sources live under `packages/guests/`. Each component has one directory.
The palette and Modbus guests use standard WASI in the guest workspace.
Shared guest libraries live under `packages/crates/`.
The [directory map](overview.md#directory-owners) names each owner once.
Each dependency inherits its governed identity from its workspace.
Directory containment does not define dependency ownership.
The operations pages own build commands and artifact comparisons.

## Shared label renderer

The label renderer is an effect-free transform from fields to ZPL printer text.
`template_id` is a graph parameter, not a caller input field.
The closed template set is `packaging`, `location`, and `product`.
An unknown template refuses during declaration validation or rendering.

The shared [label template module](../../packages/guests/label-render/src/template.rs) emits `^PW812`, `^LL1218`, and `^MD0`.
This means 812 by 1,218 dots for provisional 4-by-6-inch labels at 203 dpi.
The geometry is provisional.
There is no public interface for template authoring.

The separate blob writer uses the [blobstore host service](platform-services.md#object-storage) after rendering.
It preserves a caller's `request_id` and does not weaken object or binding authority.
A printed label, stored label, and committed application mutation remain separate outcomes.
