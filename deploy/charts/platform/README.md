# Platform chart

This chart installs shared services in `platform` and the edge in `hosts`. Use `wamn platform deploy` to install the infrastructure chart first. The platform Helm release is `wamn` in namespace `platform`.
The edge account lists and watches Service and Namespace metadata for web routes.
It also lists and watches EndpointSlices across all namespaces for application connection retries.
The infrastructure chart sets Pod Security enforcement and warnings to `restricted` in `platform`. This chart sets the same policy in `hosts`.

Use `values-kind.yaml` or `values-gcp.yaml` for the installation. The schema validates WAMN inputs. Vendored charts accept their upstream values.

Set `registryEgress` to a list of `cidr` and `port` pairs for registry access from org pods.
If the list is empty, `wamn platform deploy` derives one entry from `registryEndpoint` using `/32` for IPv4 or `/128` for IPv6.
The command requires one of these inputs. The chart writes `registryEgress` as JSON in `wamn-org-inputs`.

For kind, copy the `objectStore` block that `cargo xtask kind-cluster-create` prints.
It supplies `addressType`, `address`, `port`, and an `egress` list of `cidr` and `port` pairs.
The chart creates the `wamn-object-store` Service on port 9000 and points it at the RustFS container.
The chart passes the Service origin and egress list through `wamn-org-inputs` for environment provisioning.
The default and GCP values leave `objectStore` null.
Create the credentials Secret outside Helm. [Local platform](../../../docs/operations/deployment.md#local-platform)

`wamn platform deploy` supplies the fixed workload HTTP port and IPv4 exclusions from Rust.
The platform chart publishes both through `workloadNetwork` in `wamn-org-inputs`.

Set `nodeRoles: true` to run project database instances and environment hosts on the nodes of their role.
The chart then writes `nodeRoles` to `wamn-org-inputs`. The default `false` writes nothing and keeps the default placement. [Node roles](../../../docs/operations/deployment.md#node-roles)
Set `hostCoreInstances` to the core instance limit of each environment host pod. The chart writes it to `wamn-org-inputs`. The default null writes nothing and keeps the host default. [Host core instances](../../../docs/operations/deployment.md#host-core-instances)

The chart runs three NATS members. Each member runs JetStream and has a 16 GiB file store on a 20 GiB volume by default.
`global.natsFileStoreBytes` sets the file store size per member and identity's budget for environment accounts.
Each full resolver has a separate 1 GiB volume. Each NATS init container waits for identity to publish the operator JWT.

The infrastructure chart owns the system database, its certificates, and the `wamn-system-sql` ConfigMap. The platform chart owns the Poolers.
Before each platform install or upgrade, Helm runs a Job that calls `provision-system`. Platform artifact stamping pins its `wamn-control` image through `systemSql.image`.
The Job initializes the database and records `platformDomain` for application hosts and platform principal email addresses.
Helm deletes the previous Job before it starts a new one. Helm waits for the new Job to finish before it applies platform resources.
The kind values file sets `envDefaultCpuMillicores` to `10` for new environments. The env SQL Job reads it from `wamn-system-sql`.
If the value is absent, PostgreSQL supplies the default of 100 millicores. An existing environment keeps its stored quota.

Identity serves the fixed `global.identityIssuer` address and uses the system PostgreSQL login in `platform`. The edge sends password requests to the same hostname at `identity.passwordPort`. Only the edge can reach that port. Identity uses the socket IP for requests on the issuer port.
The chart mounts the `identity-settings` ConfigMap as a JSON file.
The `/readyz` probe succeeds when identity can read the public key set, including during the replacement key delay.
Both identity replicas share a wrapping key. With local encryption, each environment has its own OAuth wrapping key.

The infrastructure chart denies ingress in `platform` by default. The platform chart allows traffic to its shared services.
`wamn platform deploy` discovers Kubernetes API destinations and sets `apiServer` in both charts. The infrastructure chart uses them for the CloudNativePG webhook. The platform chart uses them for kind edge egress.
Run `cargo xtask preflight --chart <bundle> --print-cluster-requests` to write the input files for an offline Helm render.
Use `platform-kind.yaml` and the resolved values file for each chart from `target/preflight`.
On kind, the edge can reach org and env host groups, org control, identity, DNS and the Kubernetes API. GCP leaves edge egress open for the web bucket.

For local encryption, supply the existing `identity.oauthSecret` with a 32-byte `key`. For Cloud KMS, supply the matching project and region under `identity.oauthEncryption` and configure the pod identity. Identity stores signing keys in encrypted form.

For local mail, set `identity.localMail` to the outbox path.
For Resend, set `identity.resendSecret` to a Secret in `platform` with an `api-key` entry.
Set `identity.resendFrom` to the verified sender.
Identity uses the org and `platformDomain` to build invitation and password reset links for both mail modes.

cert-manager issues the identity, NATS, and system database roots in `platform`. trust-manager distributes the public roots to the orgs and the identity root to `hosts`. Platform database clients verify the server with `ca.crt` from cert-manager leaf Secrets.

The edge trusts the public identity CA. On kind, the platform owns the `wamn-edge-ca` Issuer in `hosts`.
It signs each org's public certificate. The platform Ingress serves local HTTP.
GCP terminates TLS at the external load balancer.

The platform chart installs admission rules for project operation accounts in environment namespaces.
