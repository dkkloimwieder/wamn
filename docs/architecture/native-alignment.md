# Native alignment

WAMN uses the public native runtime before adding its own implementation.
Every retained difference needs a concrete benefit and a condition for removal.
A new difference must update this page in the same change.
This page owns those reasons. Other architecture pages own the behavior itself.

## Upstream ownership

The root Cargo manifest pins upstream `wash-runtime` and Wasmtime. The lock file records their resolved versions. [Cargo manifest](../../Cargo.toml), [Cargo lock file](../../Cargo.lock)
The environment and platform charts pin the runtime operator. [Environment chart](../../deploy/charts/env/Chart.yaml), [Platform chart](../../deploy/charts/platform/Chart.yaml)
Upstream default providers remain disabled.
Application components use the upstream `wash-runtime` linker. Admission refuses `wasi:sockets`.

Native loading and dispatch own compilation, linking, stores, epoch interruption, and guest cancellation.
WAMN uses public `GuestCall`, `ProbeState`, `Liveness`, and bounded flush operations.
Host process construction calls native `raise_descriptor_limit()` before sizing descriptor-dependent resources.
Its Tokio runtime uses `event_interval(1)` for timely timer polling.
These choices make no general performance assertion.

## Retained WAMN implementations

| Owner | Reason retained | Condition for replacement |
| --- | --- | --- |
| [`wamn:postgres`](data-access.md) | Commands need one exclusive session through admitted SQL and transaction finalization. | Native availability alone does not authorize a second database path. |
| [`wamn:topic`](platform-services.md#publish-a-topic-message) | The host sends a message only after the commit. The host or the edge sets the app or device, depth, message ID and trace. The stock JetStream interface sends at once and takes the subject and headers from the guest. | A native publish call must join the operation transaction and keep the subject and headers under host control. |
| Ambient WASI CLI | Keep process arguments, environment and standard streams out of application and integration guests. | Native store construction must supply an empty CLI context. |
| [Import admission](platform-services.md#import-admission) | Publication refuses unsupported authority before distribution. | Preserve the project contract when considering any native replacement. |
| [Immutable workflow graph releases](overview.md#release-identity) | Project-owned declarations need admission, rollback identity, and exact provenance. | Reconsider when native links supply equivalent project and per-link authorization. |
| [Invocation authority](execution.md#native-dispatch) | The host supplies authority for each invocation. | Native dispatch owns the lifetime of each call's store. |
| [`wamn build`](../operations/building.md#native-programs-and-app-components) | Per-guest builds preserve digest identity and admission integration. | Native build and OCI publication must supply the same declared selection and admission requirements. |
| [Memory and egress enforcement](execution.md#native-dispatch) | The host and environment chart enforce guest memory and raw-socket egress. Each linear memory has a 256 MiB ceiling. The shared guest budget derives from the container limit. | The upstream runtime supplies enforcement. Host flags accept `count` for observation. |
| [Object storage](platform-services.md#object-storage) | Binding ownership requires bucket and prefix confinement plus complete-body writes. | Adopt stable `wasi:blobstore` when upstream supplies the required binding behavior by default. |
| Platform extensions | Extension installation changes the whole database and needs administrator authority. | A package-targeted mechanism must prevent effects on neighboring packages. |
| [HTTP transport](platform-services.md#outbound-http) | Native connector access does not preserve pinned peers and the required client identity and limits. | Public native APIs must preserve peer pinning, credential generations, aggregate bounds, and exact outcomes. |
| OCI certificate loading | WAMN artifact layouts need their own clients, targeted insecure-registry policy, and transport timeouts. | A public native certificate accessor or client constructor must preserve those artifact contracts. |
| [Registry credentials](platform-services.md#registry-credentials) | Server credentials require an explicit path, exact registry authority, and a narrow credential shape. | Native code must accept that path without global environment changes or broader credential forms. |
| [Expected-host routing](execution.md#routing-and-availability) | A released hostname without a binding needs a temporary-unavailability response. | Native routing must preserve the same distinction without rewriting application responses. |

Any reuse change must include its resource rules and runtime implementation together.
The adoption decision requires no benchmark.

Standard-library guests retain their original WASI imports. Admission permits the approved ambient interfaces. The host supplies an empty environment, argument list and standard streams, with no preopened directories.

The host binds [guest logging](execution.md#diagnostic-logging) through the pinned runtime's public binding hook.
The pinned runtime stays unchanged.

The shared artifact owner builds OCI clients for all artifact readers.
The OCI readers preserve WAMN configuration blobs and media types.
They require registry-targeted `HttpsExcept`, connect and read timeouts, and `ManifestUnknown` discrimination for exact republishing.
A generic upstream component transfer cannot replace them by dropping those facts.

## Current limits

The [routing contract](execution.md#routing-and-availability) retains the native 404 and readiness limitations.

The native operator can exit after an initial dial timeout to the platform NATS Service.
During a full NATS outage, Kubernetes restarts the operator with a backoff of at most 5 minutes. The operator recovers when NATS returns.
A fault-time liveness delay remains. Supervised restarts do not remove it.

The [lifecycle contract](execution.md#process-lifecycle) covers the combined host shutdown path and its connection retirement limit.

Project raw-socket admission is refused.
The [HTTP host service](platform-services.md#outbound-http) has a separate policy owner.
A change to its external address-enforcement boundary requires its own security decision.

## PostgreSQL replication dependency

The root Cargo manifest pins the `pg_walstream` fork. [Cargo manifest](../../Cargo.toml)
The fork returns typed keepalive events so idle readers can report acknowledged progress.
The fork also supports TLS client certificates.
The raw event API retains its upstream behavior.
