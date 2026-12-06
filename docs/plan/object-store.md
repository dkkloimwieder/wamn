# WAMN — Object store on kind

**Purpose:** give a kind platform an S3 store, so app file stores and app web clients work on kind as they do on GCP.
**Scope:** kind only. GCP keeps GCS, and its renders do not change.

## 1. Gaps on main

- **File stores.** A store connection is `s3` or `gcs` (`crates/connection-type/src/lib.rs::BlobstoreProvider`). The S3 client takes any endpoint and leaves the address rule to its caller (`crates/storage/src/client.rs::s3`). The file store caller always passes `wamn_http::permits_cloud_address` (`crates/blobstore/src/client.rs`), which refuses private addresses. Every address inside kind is private.
- **Binding type does not help.** A binding's target type is `registry.target.type`, `cloud` or `local` (`deploy/sql/system/0001_initial.sql`, `registry.target`). `local` means an on-site target. A kind environment uses the seeded `cloud` target.
- **Web clients.** On kind the web service has no bucket and answers `503` for every client file (`services/web/src/lib.rs::serve`). It reads only `gs://` buckets.
- **Store egress.** No network policy names a file store destination for host pods. The app chart opens HTTP connection ports only (`deploy/charts/app/templates/network-policy.yaml`).

## 2. Design

### 2.1 Store server

- RustFS runs as a Docker container next to the kind cluster, in the same way as the local registry (`xtask/src/kind.rs::ensure_registry`).
- `cargo xtask kind-cluster-create` creates the container if it is missing, and starts and reattaches it if it is stopped.
  - Container name `wamn-object-store`, on the `kind` Docker network.
  - Image `rustfs/rustfs`, pinned by digest.
  - Data in a named Docker volume, so it survives a cluster rebuild.
  - S3 on container port 9000, published on a fixed local port for the development machine. The console stays off.
- **Credentials.** On first creation the command generates an access key and a secret key and gives them to the container (`RUSTFS_ACCESS_KEY`, `RUSTFS_SECRET_KEY`). On reuse it reads them back from the container. No key is stored in the repository.
- **Buckets.** The command creates two buckets if they are missing: `wamn-files` for app file stores and `wamn-web` for web clients. It uses the S3 API through a pinned client image or the RustFS command line, and adds no Rust dependency.
- **Output.** The command prints an `objectStore` block next to the `registryEndpoint` block: address type, address, port, egress list (CIDR and port). `xtask/src/journey_cluster.rs` passes the same block to journey clusters. journey-cluster creates namespace hosts with Helm ownership after the infrastructure chart, writes the Secret hosts/wamn-object-store, and then installs the platform chart, which adopts the namespace. A manual kind install creates the Secret with kubectl.

### 2.2 Platform values

- `objectStore` is a new platform chart value. It is null by default and in `values-gcp.yaml`.
- When it is set, the platform chart renders, in namespace `platform`:
  - Service `wamn-object-store` on port 9000, with an EndpointSlice to the container address, as `deploy/charts/platform/templates/registry.yaml` does.
  - No Secret. The edge pod refers to hosts/wamn-object-store by name. Hosts use the keys of the s3 connection.
- The store origin is `http://wamn-object-store.platform.svc.cluster.local:9000`.

### 2.3 App file stores

- **Address rule.** The file store client admits a private address only when the connection's endpoint origin equals the store origin from `objectStore`. Every other origin keeps `permits_cloud_address`. Without `objectStore`, no store connection reaches a private address.
- **Carrying the value.** The origin travels from the platform values to the hosts through `wamn-org-inputs` and `crates/platform-install/src/env_install.rs`, as `registryEgress` does.
- **Egress.** When `objectStore` is set, the env chart renders `<host>-allow-host-to-object-store` with the `objectStore` egress list.
- **Connections.** On kind, a user binds an ordinary `s3` connection with the store origin, bucket `wamn-files` and the keys from the Secret hosts/wamn-object-store. There is no new connection type and no new binding field.

### 2.4 Web clients

- The web `bucket` setting accepts `s3://<bucket>` beside `gs://<bucket>`.
- With `s3://`, web opens the bucket with the `AWS_*` variables, as `crates/storage/src/publication.rs::s3` does: `AWS_ENDPOINT`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_ALLOW_HTTP`.
- On kind the platform chart sets `bucket` to `s3://wamn-web`. The edge pod takes the variables from the `objectStore` Secret and the store origin.
- The edge reads hosts/wamn-object-store by name. The wamn-web bucket is private.
- The kind edge egress policy adds the `objectStore` egress list.
- `wamn web upload --bucket s3://wamn-web` runs on the development machine with `AWS_ENDPOINT` set to the published local port. The upload code does not change.

### 2.5 Tracker

- The tracker kind journey adds §11 step 4 of `docs/plan/tracker.md` back: upload a file, attach it, and download it as another user.
- The same journey loads the tracker web client through web and gets its `index.html`.
- `docs/plan/tracker.md` drops the T10 note that leaves step 4 out on kind. The bead that records the gap closes on that commit.

## 3. Invariants

| ID | Invariant |
|---|---|
| O1 | Only the platform value `objectStore` admits a private address for a file store. Tenant connection data cannot widen it. |
| O2 | The admission covers one origin, the store origin. Any other private origin is refused. |
| O3 | Host and edge egress to the store is limited to the `objectStore` egress list. |
| O4 | With `objectStore` null, every rendered object matches main. GCP renders do not change. |
| O5 | No store key is in the repository, in Helm values or in Helm history. Keys live in the container and in the Secret hosts/wamn-object-store. |
| O6 | Every image this work adds is pinned by digest and passes the preflight image check. |
| O7 | On kind, web serves a client file from the `s3://` bucket with the same path and headers as from a `gs://` bucket. |
| O8 | The Secret exists before the platform chart installs. No step writes it while another step waits for the edge. |

## 4. Tests

| ID | Level | Test |
|---|---|---|
| T1 | Unit | The address rule admits a private address for the store origin, refuses one for any other origin, and refuses all private addresses without `objectStore`. (O1, O2) |
| T2 | Service | The storage client against a RustFS container: put, multipart put, get, delete and a presigned GET. The container comes from the shared test helper with the pinned image. |
| T3 | Render | The kind render has the Service, EndpointSlice and both egress policies, and no Secret. A render with `objectStore` null matches main. (O3, O4) |
| T4 | Unit | The web configuration accepts `s3://` and `gs://` buckets and refuses any other scheme. |
| T5 | Journey | On kind, the tracker uploads, attaches and downloads a file as another user, and web serves the tracker's `index.html`. A fresh kind install with no Secret present brings the edge up on the first platform install. (O7, O8) |
| T6 | Preflight | Preflight resolves the RustFS image. (O6) |

## 5. Slices

| Slice | Scope | Invariants | Tests |
|---|---|---|---|
| S1 Server | `kind-cluster-create` container, keys and buckets; `objectStore` value; Service and EndpointSlice; the Secret written by journey-cluster | O4, O5, O6 | T3, T6 |
| S2 File stores | Address rule; origin carried to hosts; host egress policy | O1, O2, O3 | T1, T2 |
| S3 Web | `s3://` buckets; edge variables and egress; kind `bucket` value | O3, O7 | T4 |
| S4 Tracker | Journey step 4 and client load; tracker spec edit | O7 | T5 |

S1 comes first. S2 and S3 share no files and may run side by side. S4 needs S2 and S3. S2 and S3 change the host and web images, so they share one platform image build.

## 6. Facts on main this plan relies on

| Concern | Fact |
|---|---|
| S3 client | Takes an endpoint and an address rule from its caller, and allows `http` when the endpoint scheme is `http` (`crates/storage/src/client.rs::s3_builder`). |
| Store connection | `s3` requires an HTTP origin with no path as its endpoint (`crates/connection-type/src/lib.rs`). |
| Target type | `registry.target.type` is `local` or `cloud`; only `cloud` is seeded. |
| Registry pattern | The kind registry is a Docker container with a platform Service and EndpointSlice (`deploy/charts/platform/templates/registry.yaml`). |
| Upload | The S3 upload reads the `AWS_*` variables (`crates/storage/src/publication.rs::s3`). |

## 7. Deferred

- Host egress to file stores on GCP: no policy names a store destination (§1). That holds outside kind too.
- Public file URLs on kind: `file.expose` signs URLs at the store origin, which a browser outside the cluster cannot reach.
- The file store service tests keep their MinIO container (`crates/env/tests/support/files.rs`).
- A GCS emulator on kind.
