# Study: the wasmCloud credential broker in the wamn host

This file records one study for an owner decision of 2026-12-21. The branch `study-broker` holds it and is never merged. The owner decides later if HTTP connections move to the wasmCloud credential broker of wash-runtime v2.14.0.

Each answer has a mark. F means seen in the test, or read in source at the given `file:line`. I means inferred. NV means not verified.

Source paths start at the wasmCloud v2.14.0 checkout (commit d1ffd08). `R` is `crates/wash-runtime`, `B` is `R/src/plugin/wasmcloud_broker`, and `H` is `R/src/host/http.rs`. Paths without a prefix are in this repository.

## Setup

- Guest: `packages/guests/broker-request`, built for wasm32-wasip3 by `cargo xtask prepare-tests`, which exports `WAMN_BROKER_REQUEST_COMPONENT`. Its world imports `upstream: wasmcloud:credential-broker/http-client@0.1.0` and exports `wasi:http/handler@0.3.0`.
- Call path: the test calls the guest through an exported `wasi:http/handler` behind the ingress, as the upstream test `R/tests/integration_broker_p3.rs` does. The guest sends `https://<authority><path>` of the incoming request through `upstream`. A first-byte timeout comes in the request header `x-first-byte-ns`. The guest returns the status and body, or the broker error name in `x-broker-error`. The guest never sets `Authorization`.
- Host test: `services/host/tests/broker_study.rs`. It uses `HostBuilder` with `wamn_engine::engine::build_engine(&[])`, the wash-runtime features of `services/host/Cargo.toml`, `WasmcloudBroker::new(policy)`, and an `Ingress` with a wrapper around `DefaultOutgoingHandler`. The policy binds the label `upstream` to `ClientBinding::new(Presenter::Bearer(source)).to(<tunnel host>, 443)` with a `LeasedSource`.
- Run of 2026-12-21: `cargo test -p wamn-host --test broker_study -- --ignored` passed in 6 s, through a Cloudflare quick tunnel to `wamn_http_responder::serve` in the test process.

## Cases

| Case | Request | What the guest got |
|---|---|---|
| a | GET /part/7 | 200 and the part 7 body |
| b | PUT /part/7, JSON body | 200 |
| c | GET after a renew with a wrong token, then after a renew with the right token | 401, then 200, with no restart |
| d | GET after `revoke()` | `denied(credential-unavailable)`, and no request left the host |
| e | GET /part/missing, GET /part/fail | 404, 500 |
| f | GET /part/slow with a first-byte timeout of 2 s | `indeterminate` |
| g | GET to `unbound.invalid` | `denied(destination-not-allowed)`, and no request left the host |

## 1. Does the call work in our host?

F. Yes. The call works with the production engine, the wamn feature set, a wasip3 guest and a labelled import (run of 2026-12-21).

F. The broker needs the wash-runtime feature `wasm_component_model_implements` (`R/Cargo.toml:42-45`, `R/src/plugin/mod.rs:217-221`). `services/host/Cargo.toml:37` turns it on, and the engine builder sets component-model async and the implements flag (`R/src/engine/mod.rs:182-185`, `R/src/engine/mod.rs:1905-1910`).

F. The test added these items. No product change was necessary:
- A workload owner in the start request. The broker refuses to bind a workload with no owner (`B/mod.rs:367-378`).
- The host interface `wasmcloud:credential-broker/http-client@0.1.0` with the name `upstream`.
- The dev-dependencies `rustls` (for the `client_tls_config` signature of the wrapper) and `wamn-http-responder`.
- The guest WIT, copied from wasmCloud `wit/credential-broker/wit`.

## 2. Lease renew and revoke

F. A renewed lease changes the token on the next call (case c). Each Bearer presentation reads `source.current()` again (`B/client.rs:205-214`).

F. A revoked lease stops the call before it leaves the host. The guest gets `denied(credential-unavailable)` (case d, `B/client.rs:205-208`). The router saw the call, and the wrapper saw no request.

F. `renew` replaces the value and the expiry, `revoke` clears the value and allows a later renew, and `close` ends the source for good (`R/src/host/egress_credential/mod.rs:332-371`).

I. A revoke does not take back a credential that is already in a request in flight (`B/client.rs:244-251`).

## 3. Call log

### a. What the wrapper sees

F. Yes. The wrapper saw the method, URI, request header names and request body bytes (17 bytes for case b). It also saw the response status, response header names and response body bytes (30 bytes for case a). The request header names include `authorization`. The test recorded no header value but `content-type`.

F. The broker adds the response header `wasmcloud-audit-id` after the transport returns (`B/client.rs:762`). The wrapper does not see it: it was not among the response header names in the run.

### b. Joining a wrapper call with its label and audit id

F. `send_request` gets the workload id, the request, the options and an I/O future (`H:1339-1345`). The wrapper saw the same workload id for every call of the run, and no label.

F. The broker puts the credential header and two marker extensions, `CarriesSecret` and `BrokeredRequest`, on the request (`B/client.rs:244-251`). Neither marker carries the label or the audit id.

I. No sound join with public types exists. Method, URI, workload id and guest headers can be the same for concurrent calls of one workload.

These joins are not sound:
- The order of calls: the router call comes before the send, but nothing ties the two calls together. This join is not sound, because it depends on call order inside wash-runtime.
- The most recent router or policy call before a send (not sound, call order).
- Matching by time (not sound, time).
- A thread-local value set in the router and read in the wrapper (not sound, thread-local).
- Matching by method and URI (not sound, concurrent calls repeat them).

F. A refused call can reach the router and never reach the wrapper (case d). A DPoP retry can send twice under one audit id (`B/client.rs:708-726`). Both break a one-to-one match.

### c. `OutgoingHandler` methods the wrapper must pass on

F. All lines are in `H`. The trait default applies to each method that the wrapper does not pass on.

| Method | Default, and what is lost | Line |
|---|---|---|
| `send_request` | Required | 1339 |
| `client_tls_config` | `None`: system roots in place of the configured ones | 1355 |
| `set_caller_tls` | Refuses a caller TLS policy that is not empty | 1370 |
| `destination_tls` | `Default`: TLS selection per destination is lost | 1389 |
| `send_request_with` | Sends only the default TLS selection and refuses others. Brokered HTTP uses this method | 1402 |
| `never_presents_client_identity` | `false`: the promise of no client identity is lost | 1422 |
| `grpc_transport_carrying_secret_with` | `Ok(None)` for other TLS: gRPC calls that carry a secret are refused | 1430 |
| `grpc_transport_for` | Ignores the URI | 1450 |
| `grpc_transport_with` | Refuses other TLS | 1462 |
| `grpc_transport` | `None`: gRPC pooling and shared quota are lost | 1484 |
| `grpc_transport_carrying_secret` | `None`: gRPC calls that carry a secret are refused | 1493 |
| `accepts_secrets` | `false`: the broker cannot send at all | 1515 |
| `network_only` | `false`: network routing per destination is lost | 1523 |
| `on_workload_bind` | No-op: pool sizing is lost | 1534 |
| `on_workload_unbind` | No-op: cleanup is lost | 1544 |
| `install_egress_gate` | No-op: address filtering is lost | 1556 |
| `presents_workload_identity` | `false`: granted mTLS access is lost | 1563 |
| `permits_delegated_transport` | `false`: delegated transport is lost | 1570 |
| `install_workload_credentials` | No-op: workload credentials are not installed | 1583 |

The test wrapper passes on all 19 methods.

## 4. What the guest gets, and deadlines

F. Upstream 401, 404 and 500 come back as a normal response with that status (cases c and e, `B/client.rs:699-734`).

F. A slow first byte with a guest first-byte timeout gives `indeterminate` (case f). The transport error `ConnectionReadTimeout` maps to `indeterminate` (`R/src/host/http_client.rs:727-729`, `B/client.rs:818-845`).

F. A revoked lease gives `denied(credential-unavailable)`, and a host that is not bound gives `denied(destination-not-allowed)` (cases d and g, `B/client.rs:135-140`, `B/client.rs:205-214`).

F. For a guest that sets no timeout, the connect, first-byte and between-bytes timeouts are 600 s each (`R/src/host/http_client.rs:981-1004`). Today the wamn transport ends a call at the earlier of now plus 30 s and 1 s before the invocation end (`crates/app/src/lib.rs:12-15`, `crates/http/src/transport.rs:127-133`).

I. To end a brokered call 1 s before the invocation deadline, a hook must know that deadline. The `OutgoingHandler` wrapper (`IngressBuilder::outgoing_handler`, `H:2757`) can put a time limit on `send_request_with` and on the body streams. But `send_request_with` gets only the workload id. So the wrapper cannot tell which invocation of a workload sent the call, as in 3b. The router only allows or refuses, and the policy binds and audits (`H:475-482`, `B/mod.rs:84-103`). `ClientBinding` has no timeout option (`B/client.rs:92-119`). No public hook in v2.14.0 gives the invocation deadline of a brokered call.

## 5. Does the stock runtime operator send the workload owner?

F. Yes, for a host that says that it accepts the owner. The stock washlet sets the host label `runtime.wasmcloud.dev/accepts-workload-owner` (`R/src/washlet/mod.rs:2535`). The operator finds the owner and sends its type, name and UID only to a host with that label (`runtime-operator/internal/controller/runtime/workload_controller.go:1084-1114`, `runtime-operator/internal/controller/runtime/workload_controller.go:1401-1487`). It puts the owner in the workload start request (`runtime-operator/internal/controller/runtime/workload_controller.go:392-417`).

F. The washlet turns the wire owner into `WorkloadOwner` (`R/src/washlet/mod.rs:2020-2058`). The broker copies `item.workload_owner()` into `BrokerCaller.owner` and refuses to bind without it (`B/mod.rs:367-378`).

NV. The wamn host does not run the stock washlet. This study did not check if the wamn host sets that label or passes the owner on.
