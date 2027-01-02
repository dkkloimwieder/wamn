# Platform chart

This chart installs shared services in `platform` and the edge in `hosts`. For a [first install](../../../docs/operations/deployment.md#deployment), run `wamn platform deploy <values> --only infrastructure --system-database new` first. The platform Helm release is `wamn` in namespace `platform`.
The edge account lists and watches Service and Namespace metadata for web routes.
It also lists and watches EndpointSlices across all namespaces for application connection retries.
The infrastructure chart sets Pod Security enforcement and warnings to `restricted` in `platform`. This chart sets the same policy in `hosts`.

Use `values-kind.yaml` or `values-gcp.yaml` for the installation. The schema validates WAMN inputs. Vendored charts accept their upstream values.

Set `registryEgress` to a list of `cidr` and `port` pairs for registry access from org pods.
If the list is empty, `wamn platform deploy` derives one entry from `registryEndpoint` using `/32` for IPv4 or `/128` for IPv6.
The command requires one of these inputs. The chart writes `registryEgress` as JSON in `wamn-org-inputs`.

For kind, copy the `objectStore` and `postgres` blocks that `cargo xtask kind-cluster-create` prints.
The `postgres` block supplies the backup destination.
The `objectStore` block supplies `addressType`, `address`, `port`, and an `egress` list of `cidr` and `port` pairs.
The chart creates the `wamn-object-store` Service on port 9000 and points it at the RustFS container.
The chart passes the Service origin and egress list through `wamn-org-inputs` for environment provisioning.
Create the credentials Secret outside Helm. [Local platform](../../../docs/operations/deployment.md#local-platform)

The default and GCP values leave `objectStore` null.
For S3 backups, set `objectStore.egress` to the storage CIDR blocks and TCP ports.
For `gcs`, the default allows `199.36.153.4/30` on TCP port 443 and the GKE metadata server.
An explicit list replaces these [backup egress rules](../../../docs/operations/backup-and-recovery.md#backup-egress).

Set `postgres.backup.bucketPrefix` and `postgres.backup.provider` to enable storage.
Use `gcs` for GKE pod identity.
For `s3`, also set `endpoint` to the service URL and `secret` to the Secret name.
Use an HTTP or HTTPS endpoint with a host. Omit user information, the query and the fragment.
Create that Secret in each database namespace with entries `ACCESS_KEY_ID` and `ACCESS_SECRET_KEY`.
Keep credentials out of Helm values.
For S3, create the buckets and grant each database account access to its own bucket.
For `gcs`, `wamn platform deploy` creates `<bucketPrefix>-platform` and `wamn env create` creates `<bucketPrefix>-<org>--<env>`.
Both commands grant [database access](../../../docs/operations/backup-and-recovery.md#buckets-and-access). Each name has a limit of 63 bytes.
The system database uses `systemDatabase.backup.cadence` and `systemDatabase.backup.retention`.
The defaults are `0 0 2 * * *` and `14d`.
Platform deploy supplies the resolved bucket in `systemDatabase.bucket` to the infrastructure chart.
The ScheduledBackup name is `<archive>-backup`. The first archive name is the Cluster name.
Use a lowercase RFC 1123 subdomain of at most 56 characters for `systemDatabase.archive`.
CloudNativePG uses the schedule name as a label value, which permits 63 characters.
Each new archive starts an immediate backup. Helm removes the schedule when you disable backups.
For recovery, use the [system database restore procedure](../../../docs/operations/backup-and-recovery.md#restore-the-system-database).

`wamn platform deploy` supplies the fixed workload HTTP port and IPv4 exclusions from Rust.
The platform chart publishes both through `workloadNetwork` in `wamn-org-inputs`.

Only provider `gcp` adds the `gcp` JSON entry to `wamn-org-inputs`.
Set `gcp.projectId` and `gcp.projectNumber` together. The number must be a string that matches `^[1-9][0-9]*$`.
The entry contains `projectId`, `projectNumber` and `region`. The chart derives the region from `gcp.zone` with the same helper as the collector.
The entry also includes `address`, `certificateMap` and `dnsZone` from `edge.gateway`. Set `dnsZone` to the Cloud DNS zone name in `gcp.projectId`.
Use a [gcloud login with access to keys and buckets](../../../docs/operations/gcp.md#operator-permissions).

Set `cloudnative-pg.replicaCount`, `plugin-barman-cloud.replicaCount` and `control.replicas` in the platform values file.
Each defaults to one pod. The GCP values select two. Pods prefer separate nodes but can share one.
The platform passes `control.replicas` to each org through `controlReplicas` in `wamn-org-inputs`.

Set `nodeRoles: true` to run project database instances and environment hosts on the nodes of their role.
The chart then writes `nodeRoles` to `wamn-org-inputs`. The default `false` writes nothing and keeps the default placement. [Node roles](../../../docs/operations/deployment.md#node-roles)
Set `hostCoreInstances` to the core instance limit of each environment host pod. The chart writes it to `wamn-org-inputs`. The default null writes nothing and keeps the host default. [Host core instances](../../../docs/operations/deployment.md#host-core-instances)

The chart runs three NATS members. Each member runs JetStream and has a 16 GiB file store on a 20 GiB volume by default.
`global.natsFileStoreBytes` sets the file store size per member and identity's budget for environment accounts.
Each full resolver has a separate 1 GiB volume. Each NATS init container waits for identity to publish the operator JWT.

The infrastructure chart owns the system database, its certificates, and the `wamn-system-sql` ConfigMap. The platform chart owns the Poolers.
Both charts use the shared [system database template](../infrastructure/templates/_system-database.tpl) to check `systemDatabase.instances`.
The default is 1 with one pod per Pooler and the `Recreate` strategy. Both charts reject 2.
With 3 or more instances, the primary requires one synchronous standby. Database instances can check each other on TCP port 8000 if the Kubernetes API is unavailable.
Each Pooler then runs two pods and replaces one at a time without adding a third. Both the database and each Pooler prefer separate nodes.
The chart splits [endpoint connection limits](../../../docs/architecture/data-access.md#system-database) between pods.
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
`wamn platform deploy` discovers Kubernetes API destinations and sets `apiServer` in both charts. The infrastructure chart uses them for the CloudNativePG webhook. The platform chart uses them for edge egress.
Run `cargo xtask preflight --chart <bundle> --print-cluster-requests` to write the input files for an offline Helm render.
Use `platform-kind.yaml` and the resolved values file for each chart from `target/preflight`.
The edge can reach org and environment host groups, org control, identity, the collector, DNS and the Kubernetes API.
On GCP, it can also reach NodeLocal DNSCache, the metadata server and Cloud Storage through the restricted range.
Set up [private DNS](../../../docs/operations/gcp.md#private-dns-zones) before you apply the policies.

For local encryption, supply the existing `identity.oauthSecret` with a 32-byte `key`. For Cloud KMS, supply the matching project and region under `identity.oauthEncryption`. The operator commands create missing keys and grant access through Workload Identity. Identity stores signing keys in encrypted form.

For local mail, set `identity.localMail` to the outbox path.
For Resend, set `identity.resendSecret` to a Secret in `platform` with an `api-key` entry.
Set `identity.resendFrom` to the verified sender.
Identity uses the org and `platformDomain` to build invitation and password reset links for both mail modes.

cert-manager issues the identity, NATS, and system database roots in `platform`. trust-manager distributes the public roots to the orgs and the identity root to `hosts`. Platform database clients verify the server with `ca.crt` from cert-manager leaf Secrets.

The edge trusts the public identity CA. On kind, the platform owns the `wamn-edge-ca` Issuer in `hosts`.
It signs each org's public certificate. The platform Ingress serves local HTTP.
GCP terminates TLS at the external load balancer.

The platform chart installs admission rules for project operation accounts in environment namespaces.
