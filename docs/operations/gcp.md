# Google Cloud

This page describes cloud prerequisites and operations for project `wamn-dev`.
See [the deployment boundary](#4-platform-deployment-boundary) before deployment.

Set these variables before you run commands as the agent.

```bash
export CLOUDSDK_CONFIG=$HOME/.config/gcloud-wamn-agent
export GOOGLE_APPLICATION_CREDENTIALS="$CLOUDSDK_CONFIG/application_default_credentials.json"
export KUBECONFIG=$HOME/.kube/wamn-dev
```

## Cloud credentials and prerequisites

Use the project, zone, and cluster name in the GCP values file when you get cluster credentials. [GCP values](../../deploy/charts/platform/values-gcp.yaml)
Install `gke-gcloud-auth-plugin` on the deployment host so kubectl can use the gcloud login.

## Who runs these commands

The agent uses only the `CLOUDSDK_CONFIG` directory and `KUBECONFIG` file shown above. It never uses the owner's gcloud configuration or kubeconfig.
The agent passes `--account=wamn-agent@wamn-dev.iam.gserviceaccount.com` and `--project=wamn-dev` on every `gcloud` command.
The agent prints the output of this command first. If the list shows any other account, the agent stops.

```bash
gcloud auth list --account=wamn-agent@wamn-dev.iam.gserviceaccount.com --project=wamn-dev
```

The agent never acts as another service account. It never uses `--impersonate-service-account` or key files.
If Google Cloud refuses a command, the agent stops and reports the command and the missing permission.
The agent never retries with another account.
Every GCP change requires an owner block that names it.

The owner handles billing, API setup, quotas, IAM grants, secrets, and teardown approval.
An owner block can assign a named change to the agent. See [1. Owner inputs](#1-owner-inputs).

The owner granted the agent these project roles. The agent read their permission lists on 2026-12-06.

- `roles/artifactregistry.writer`
- `roles/certificatemanager.editor`
- `roles/cloudbuild.builds.editor`
- `roles/cloudkms.admin`
- `roles/compute.instanceAdmin.v1`
- `roles/compute.loadBalancerAdmin`
- `roles/container.admin`
- `roles/container.viewer`
- `roles/iam.serviceAccountUser`
- `roles/logging.viewer`

On 2027-01-01, the agent account received two more project roles for the GKE check. Both end on 2027-01-08 at 05:00 UTC.

- `roles/storage.admin` with the condition title `part2-storage`, to create the backup buckets
- `roles/dns.admin` with the condition title `part2-dns`, to create the zone `wamn-storage`

The same step enabled the API `cloudresourcemanager.googleapis.com`.
The owner allowed the agent to use the owner's gcloud login for these commands, once. This exception is over.
Google accepted both roles in less than two minutes.

On 2027-01-02, the owner granted the agent account `roles/artifactregistry.admin` on project `wamn-dev`.
The grant has no condition and no end date.
The agent then removed the same role from the agent account on repository `wamn`.

The owner also granted `wamnAgentIam`, `wamnAgentSaCreate`, and `wamnAgentTofuRead`.
The agent cannot read the permission lists for these custom roles or the project IAM policy.

Resource policies showed these results for the agent on 2026-12-06.

- The Cloud DNS zone `wamn-dev` grants `roles/dns.admin`. On 2027-01-01, this grant had no condition, so it has no end date.
- The `wamn-dev-web` bucket grants both roles listed in owner input 9.
- The `wamn-dev-otel` bucket grants `roles/storage.objectViewer`.
- The `wamn-dev-tofu-state` bucket grants `roles/storage.objectAdmin`, `roles/storage.objectViewer`, and `roles/storage.legacyBucketReader`.
- Before the 2026-12-06 grants, the `wamn-dev-backups` bucket, the `wamn` KMS key ring, and its `etcd` and `oauth-token` keys showed no direct grants for the agent.

After those grants, the recorded `oauth-token` policy listed direct principals for identity (`platform/identity`) and control (`dkk/wamn-control-dkk`).
It also listed the older `hosts` namespace grant `principalSet://iam.googleapis.com/projects/540250462877/locations/global/workloadIdentityPools/wamn-dev.svc.id.goog/namespace/hosts`.

The agent cannot confirm the grant in owner input 3 because it cannot read the secret's IAM policy.

The agent can read compute quotas, instances, disks, networks, subnets, firewall rules, and addresses. It can read forwarding rules, proxies, URL maps, backend services, health checks, and network endpoint groups.
It can read GKE clusters and server configuration, Artifact Registry repositories, KMS key rings, keys and key IAM policies, service accounts, and Certificate Manager resources.
It can list enabled services and read `wamn-dev` DNS records and the [guard state object](#2-project-resources).

Without `roles/storage.admin`, the agent cannot list buckets. The agent cannot list quota preferences, Pub/Sub topics, secrets, or custom roles. It cannot read the billing budget, guard function, or scheduler job. It cannot read IAM policies for service accounts or the Cloud Run service.

## Operator permissions

On GCP, `wamn platform deploy`, `wamn org create` and `wamn env create` run `gcloud` with the operator's active login.
`wamn platform rollout` needs the permissions of both create commands, because it repeats the org install and environment creation.
The agent account can create buckets only until 2027-01-08. [Agent roles](#who-runs-these-commands)

| Resource | Permissions for the operator | Predefined role that includes them |
| --- | --- | --- |
| Cloud KMS project | `cloudkms.keyRings.list`, `cloudkms.keyRings.create`, `cloudkms.cryptoKeys.list`, `cloudkms.cryptoKeys.create`, `cloudkms.cryptoKeys.getIamPolicy`, `cloudkms.cryptoKeys.setIamPolicy` | `roles/cloudkms.admin` |
| Backup project | `storage.buckets.list`, `storage.buckets.create`, `storage.buckets.get`, `storage.buckets.getIamPolicy`, `storage.buckets.setIamPolicy` | `roles/storage.admin` |
| Certificate Manager in `gcp.projectId` | `list` and `create` on `certificatemanager.dnsauthorizations`, `certificatemanager.certs` and `certificatemanager.certmapentries`, `certificatemanager.certs.get`, `certificatemanager.dnsauthorizations.use`, `certificatemanager.certs.use`, `certificatemanager.operations.get` | `roles/certificatemanager.editor` |
| DNS zone `edge.gateway.dnsZone` | `dns.resourceRecordSets.list`, `dns.resourceRecordSets.create`, `dns.changes.create` | `roles/dns.admin` |
| Reserved global address `edge.gateway.address` | `compute.globalAddresses.get` | `roles/compute.viewer` |
| Artifact Registry project in `registry` | `artifactregistry.repositories.list`, `artifactregistry.repositories.create`, `artifactregistry.repositories.getIamPolicy`, `artifactregistry.repositories.setIamPolicy` | `roles/artifactregistry.admin` |

`wamn org create` needs the last four rows. Grant the role at project level for repository creation.
`wamn env create` needs the first two rows and the two IAM policy permissions in the last row.

Each call uses `--project`, `--quiet` and `--format=json`. The commands do not select an account or use impersonation.
They stop if `gcloud` is missing, a call exceeds two minutes or a read fails.

### Keys and backup buckets

For infrastructure or platform installs and upgrades, deploy checks the inputs and system Cluster before it prepares Google resources.
It does this before Helm changes the cluster. It skips this step for `--only logs`.
Environment creation checks the names and bundle inputs first. It prepares resources before the SQL Job.
It reads `projectId`, `projectNumber` and `region` from the `gcp` entry in `wamn-org-inputs`.
If the entry is missing on GCP, it stops. Run `wamn platform deploy` first.

| Command | Cloud KMS key | Accounts that use the key | Cloud Storage backup bucket | Database account |
| --- | --- | --- | --- | --- |
| `wamn platform deploy` | `platform` | `platform/identity` | `<bucketPrefix>-platform` | `platform/wamn-system-database` |
| `wamn env create` | `<org>--<env>` | `<org>/wamn-control-<org>` and `<org>--<env>/wamn-host-<org>--<env>` | `<bucketPrefix>-<org>--<env>` | `<org>--<env>/wamn-database` |

Only the `gcp` encryption provider triggers Cloud KMS calls. Deploy uses the project and region in `identity.oauthEncryption`.
Environment creation reads these from `oauthEncryption` in `wamn-org-inputs`.
They run `gcloud kms keyrings list` and `gcloud kms keys list` and match full resource names.
They use `gcloud kms keyrings create` for a missing `wamn` ring and `gcloud kms keys create` with `--purpose encryption` for a missing key.
They stop if an existing key lacks purpose `ENCRYPT_DECRYPT` or its primary version is not `ENABLED`.
They do not check rotation or protection level. See [Cloud KMS key creation](https://docs.cloud.google.com/kms/docs/create-key) and [key permissions](https://docs.cloud.google.com/kms/docs/iam).

Only `gcs` backups trigger storage calls. S3 and deployments without a backup destination skip them.
The commands run `gcloud storage buckets list --raw` in `gcp.projectId`.
For a missing bucket they run `gcloud storage buckets create` and then `gcloud storage buckets describe` with `--raw`.
Even if creation fails, they try to describe the bucket. If that fails too, they report the creation error. Another project may own the name.
They check the listed or returned bucket against `gcp.projectNumber` and the region from `gcp.zone`. Region names ignore case.
They require uniform bucket-level access, enforced public access prevention and 30 days of soft delete (2592000 seconds).
They report all differences for that bucket together and stop before granting access.
If the project number differs, check both the bucket owner and `gcp.projectNumber`.

For each key or bucket, the commands run `get-iam-policy` and use `add-iam-policy-binding` with `--condition=None` only for missing grants.
A grant must match the role and member without a condition.
The commands build each Workload Identity principal from `gcp.projectNumber`, `gcp.projectId`, the namespace and the account.
They grant `roles/cloudkms.cryptoKeyEncrypterDecrypter` only to the listed key users and the [backup roles](backup-and-recovery.md#buckets-and-access) only to the listed database account.
They never remove grants, change existing key or bucket settings, or delete keys or buckets.

### Org certificate and addresses

Before Helm changes the org, `wamn org create` and `wamn platform rollout` prepare these resources in `gcp.projectId`.
`D` is `<org>.<platformDomain>`. The commands read `address`, `certificateMap` and `dnsZone` from the `gcp` entry in `wamn-org-inputs`.

| Order | Resource | Name | Value |
| --- | --- | --- | --- |
| 1 | DNS authorization | `org-<org>` | `D` |
| 2 | CNAME record | The name that the authorization returns | The target that the authorization returns |
| 3 | Certificate | `org-<org>` | `*.D` with the DNS authorization |
| 4 | Entry in the certificate map | `org-<org>` | `*.D` with the certificate |
| 5 | A record | `D` | The reserved address |
| 6 | A record | `*.D` | The reserved address |

The wildcard record covers the management address and every environment of the org. `wamn env create` makes no DNS record.
All records have a TTL of 300 seconds. Keep the CNAME, because Google uses it to renew the certificate.

The commands read each resource first and create it only if it is missing.
If a resource differs, they stop with the found and the expected value. They never change or delete a resource.
If a run stops, run the same command again. It continues with the missing resources. A failed certificate needs more steps, as described below.

`wamn org create` then waits until the certificate is active, and only then invites the owner. Google can need up to 60 minutes.
After 60 minutes, the command stops without an invitation. Run the same command again.
`wamn platform rollout` does not wait for the certificate.

<a id="failed-org-certificate"></a>

If Google reports the state `FAILED`, the command stops without an invitation and prints the reason from Google.
A repeated command finds the same failed certificate and stops again. The command does not delete it. Do these steps:

1. Correct the cause that the message names.
2. Delete the map entry of the org, then its certificate. Google refuses to delete a certificate that a map entry uses.

   ```bash
   gcloud certificate-manager maps entries delete 'org-<org>' --map=wamn-edge --project wamn-dev \
     --account=wamn-agent@wamn-dev.iam.gserviceaccount.com
   gcloud certificate-manager certificates delete 'org-<org>' --project wamn-dev \
     --account=wamn-agent@wamn-dev.iam.gserviceaccount.com
   ```

3. Run the same command again. It creates both resources and waits for the new certificate.

### Registry access

The commands use `registry` in the platform values to locate the platform repository.
If the address is outside Artifact Registry, they report that they skip the registry setup.

`wamn org create` creates the [org repository](building.md#pushing-a-package) before Helm runs.
It expects format `DOCKER`, mode `STANDARD_REPOSITORY` and `dockerConfig.immutableTags` absent or false.
If an existing repository differs, the command stops and shows the actual and expected values.
It never changes repository settings or deletes a repository.

- `wamn org create` grants `roles/artifactregistry.reader` to namespace `<org>` on both the platform and org repositories.
- It grants `roles/artifactregistry.writer` on `org-<org>` only to the [publishing account](../architecture/control.md#registry-access) `<org>/wamn-publish-<org>`.
- `wamn env create` grants `roles/artifactregistry.reader` to namespace `<org>--<env>` on both repositories.

Namespace grants cover all service accounts in the namespace.
`wamn platform rollout` repeats this setup for the orgs and environments it updates.
The commands add only missing grants. A grant with a condition does not count.

## 1. Owner inputs

The owner supplies these external cloud inputs.

1. The agent identity. `CLOUDSDK_CONFIG` holds the login of `wamn-agent@wamn-dev.iam.gserviceaccount.com`.
   `wamn web upload` reads the credentials file that `GOOGLE_APPLICATION_CREDENTIALS` names.
   `KUBECONFIG` names the agent's dedicated file for cluster access.
2. The disk quotas. The NATS JetStream file stores use `standard-rwo` (`pd-balanced`).
   The collector queue uses `standard` (`pd-standard`).
   The `wamn-pg-1` volume uses the cluster default, `standard-rwo`.
   A teardown keeps the project quota preferences. [Compute quotas](#compute-quotas)

3. Read access for the agent on the Secret Manager secret `identity-resend`, which holds the Resend key. A teardown keeps the secret and the Secret Manager API because they belong to the project. The owner enables the API, creates the secret, and grants the agent read access to it.

   <a id="prepare-resend-key"></a>

   Define `prepare_resend_key` in each owner or agent shell that handles the key. The function uses Python 3.
   It trims trailing whitespace and rejects empty keys, remaining whitespace, and keys over 1,024 bytes.

   ```bash
   prepare_resend_key() {
     python3 -c '
   import base64
   import sys

   # Use the same Unicode whitespace as Rust.
   whitespace = (
       " \t\n\v\f\r\u0085\u00a0\u1680"
       "\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200a"
       "\u2028\u2029\u202f\u205f\u3000"
   )
   try:
       key = sys.stdin.buffer.read().decode("utf-8").rstrip(whitespace)
   except UnicodeDecodeError:
       sys.exit("Resend configuration refused")
   encoded = key.encode("utf-8")
   if not encoded or len(encoded) > 1024 or any(char in whitespace for char in key):
       sys.exit("Resend configuration refused")
   sys.stdout.buffer.write(base64.b64encode(encoded))
   '
   }
   ```

   <a id="upload-resend-key-version"></a>

   Write the key to a private file with mode `0600`. Set `KEY_FILE` to the path to that file.
   Use `prepare_resend_key` from the preceding step.
   Define `upload_resend_version` in the owner shell. It uploads a nonempty key and prints the new version number.

   ```bash
   upload_resend_version() (
     set +x
     set -e -o pipefail
     encoded_key=$(prepare_resend_key < "$KEY_FILE")
     printf '%s' "$encoded_key" | base64 -d | gcloud secrets versions add identity-resend --project wamn-dev \
       --data-file=- --format='value(name.basename())'
   )
   ```

   Run this block only for initial setup.

   ```bash
   (
     set -e
     gcloud services enable secretmanager.googleapis.com --project wamn-dev
     gcloud secrets create identity-resend --project wamn-dev --replication-policy automatic
     upload_resend_version
     gcloud secrets add-iam-policy-binding identity-resend --project wamn-dev \
       --member serviceAccount:wamn-agent@wamn-dev.iam.gserviceaccount.com \
       --role roles/secretmanager.secretAccessor
   )
   ```

   If the upload fails after Secret creation, fix the error. Run `upload_resend_version` again.
   After the upload succeeds, run the IAM grant command. If only the grant fails, retry that command.

4. Workload Identity grants for service accounts and namespaces.
   Workload Identity authenticates Kubernetes workloads to Google Cloud without service-account keys.
   Use the [operator login](#operator-permissions) for key, backup bucket and registry access.
   The org chart creates `<org>/wamn-control-<org>`.
   The environment chart creates `<org>--<env>/wamn-host-<org>--<env>` for the shared host group.
   The environment and project Jobs use `<org>--<env>/wamn-env` and `<org>--<env>/<coordinate>-operation`, respectively.

   Use project number `540250462877` for `wamn-dev`.
   The `gcloud projects describe wamn-dev --project wamn-dev --format 'value(projectNumber)'` command needs the Cloud Resource Manager API.
   The API is enabled in `wamn-dev` since 2027-01-01.
   Set the project number for the grants in the next inputs.

   ```bash
   NUMBER=540250462877
   ```

   Enable the Cloud KMS API in the project from `identity.oauthEncryption`.

   ```bash
   KMS_PROJECT=wamn-dev
   gcloud services enable cloudkms.googleapis.com --project "$KMS_PROJECT"
   ```

   Identity uses the `platform` key for session signing keys and NATS signing keys.
   Control uses each environment key to encrypt connection credentials, OAuth tokens and authorization verifiers.
   The host reads credentials and refreshes tokens.
   Under owner block D, the agent granted control access to the old `oauth-token` key.

   The owner decided that the entire org namespace and the entire environment namespace can read the registry (D, 2026-11-21).
   `wamn org create` and `wamn env create` make these grants. [Registry access](#registry-access)

   On 2026-12-06, temporary pods in `dkk--prod` (`wamn-env`, `app.kubernetes.io/component=wamn-worker`) and `dkk` (`wamn-control-dkk`, `app.kubernetes.io/name=c-dkk`) used metadata server tokens to read `https://us-central1-docker.pkg.dev/v2/wamn-dev/wamn/wamn/packages/manifests/<digest>` and received HTTP 200.
   Both used `curlimages/curl` by digest at the `restricted` Pod Security level, and the `dkk` readiness probe always failed to keep Service traffic away.
   Repeat with the same pod configuration under existing RBAC and policies, then delete both pods as in the original test.

   For another target, use its configured repositories and buckets.
   These direct grants need no Google service account or `iam.gke.io` annotation.
   A teardown keeps the grants because IAM owns them.
   [GKE workload authentication](https://docs.cloud.google.com/kubernetes-engine/docs/how-to/workload-identity) describes the direct principal format.

5. The telemetry bucket and its writer. The bucket `wamn-dev-otel` deletes an object 30 days after upload.
   The collector reads bucket metadata at startup. `roles/storage.legacyBucketReader` grants `storage.buckets.get` for that read.
   `roles/storage.objectCreator` lets the collector write objects.
   A teardown keeps the bucket and its IAM grants.

   ```bash
   echo '{"rule":[{"action":{"type":"Delete"},"condition":{"age":30}}]}' > /tmp/otel-lifecycle.json
   gcloud storage buckets create gs://wamn-dev-otel --project wamn-dev --location us-central1 \
     --uniform-bucket-level-access --lifecycle-file=/tmp/otel-lifecycle.json
   ```

   Set `NUMBER` as in owner input 4. Grant both roles directly to `platform/otel-collector`.

   ```bash
   gcloud storage buckets add-iam-policy-binding gs://wamn-dev-otel --project wamn-dev \
     --member "principal://iam.googleapis.com/projects/$NUMBER/locations/global/workloadIdentityPools/wamn-dev.svc.id.goog/subject/ns/platform/sa/otel-collector" \
     --role roles/storage.objectCreator
   gcloud storage buckets add-iam-policy-binding gs://wamn-dev-otel --project wamn-dev \
     --member "principal://iam.googleapis.com/projects/$NUMBER/locations/global/workloadIdentityPools/wamn-dev.svc.id.goog/subject/ns/platform/sa/otel-collector" \
     --role roles/storage.legacyBucketReader
   ```

   The chart renders no `iam.gke.io` annotation, so the collector uses its direct principal.
   On 2026-12-06 at 17:45 UTC, the collector started and the platform release deployed.
   The bucket received a trace object under `traces/year=2026/month=12/day=06/hour=17/`.

6. The approval of the teardown of section 3. The teardown deletes every database.

7. The cost guard state bucket `gs://wamn-dev-tofu-state` in `us-central1`.

   If the bucket is missing, the owner creates it:

   ```bash
   gcloud storage buckets create gs://wamn-dev-tofu-state --project wamn-dev --location us-central1 \
     --uniform-bucket-level-access
   ```

8. Read access to `gcp.buckets.web` for the Rust edge.
   The edge chart renders the Kubernetes service account `hosts/wamn-edge`.
   Grant that account `roles/storage.objectViewer` on the web bucket through Workload Identity.
   Set `NUMBER` as in owner input 4.
   If the grant is missing, the owner runs this command.

   ```bash
   gcloud storage buckets add-iam-policy-binding gs://wamn-dev-web --project wamn-dev \
     --member "principal://iam.googleapis.com/projects/$NUMBER/locations/global/workloadIdentityPools/wamn-dev.svc.id.goog/subject/ns/hosts/sa/wamn-edge" \
     --role roles/storage.objectViewer
   ```

   For another project, use its project number, `gcp.projectId`, and `gcp.buckets.web`.
   The direct grant uses the Kubernetes service account identity. [GKE workload authentication](https://docs.cloud.google.com/kubernetes-engine/docs/how-to/workload-identity)

9. Read and create access to `gcp.buckets.web` for web uploads.
   The uploader reads the completion index and existing objects before it writes.
   The agent runs `wamn web upload`. Control operation Jobs do not upload web artifacts.
   Grant the agent both roles.

   ```bash
   for ROLE in roles/storage.objectViewer roles/storage.objectCreator
   do
     gcloud storage buckets add-iam-policy-binding gs://wamn-dev-web --project wamn-dev \
       --member serviceAccount:wamn-agent@wamn-dev.iam.gserviceaccount.com --role "$ROLE"
   done
   ```

Cloud artifact production uses these owner inputs and never creates their grants or budget. If an input is missing, the cloud operation fails.

## 2. Project resources

The teardown keeps these project resources. Set them up once.

- The APIs, quotas, and daily guard that sets every pool to zero nodes at 03:00 New York time.
- The `gs://wamn-dev-web` bucket has these grants and the project legacy bucket roles.
  - `roles/storage.objectViewer` grants access to `principal://iam.googleapis.com/projects/540250462877/locations/global/workloadIdentityPools/wamn-dev.svc.id.goog/subject/ns/hosts/sa/wamn-edge` and the Google service accounts `wamn-agent` and `wamn-edge`.
  - `roles/storage.objectCreator` grants access to `principalSet://iam.googleapis.com/projects/540250462877/locations/global/workloadIdentityPools/wamn-dev.svc.id.goog/namespace/hosts` and the Google service accounts `wamn-agent` and `wamn-blob`.

  The agent removed `allUsers` from `roles/storage.objectViewer` on 2026-12-07 UTC.
  An unsigned request to an object URL now returns HTTP 403.
  The edge still returns HTTP 200 for `https://dkk.wamn.dev/` and both asset files.
- The Google service accounts `wamn-edge` and `wamn-blob`. The display name of `wamn-blob` is `wamn host blob store`.
  The charts and deployment docs show no consumer for either Google service account.
- The `wamn` KMS key ring and its keys `oauth-token` and `etcd`. The recorded grants for `oauth-token` predate the separate keys in owner input 4. The charts name no consumer for `etcd`.
- The cost guard `wamn-guard` acts once when a budget message crosses a threshold. At 50 percent it only logs, at 90 percent it sets every pool to 0 nodes, and at 100 percent it unlinks billing. It keeps the last threshold of the month in `gs://wamn-dev-tofu-state/guard/state.json`. The first message of a new month resets it.
- The platform repository in `wamn-dev` is `us-central1-docker.pkg.dev/wamn-dev/wamn`.
  The `wamn` repository permits tag updates. The `wamn-kind` repository uses immutable tags.
  Its `delete-older-than-7-days` cleanup policy sets action `DELETE`, age older than 7 days, and tag state `ANY`.
  Cloud Functions created `gcf-artifacts` for the guard function image.
- Each org has a repository `org-<org>` with [reader and writer grants](#registry-access).
  See the [package and component paths](building.md#pushing-a-package).
  On 2027-01-02, the setup code created `org-dkk` with its three grants, without a cluster. A second run changed nothing.
- The buckets `wamn-dev-web` and `wamn-dev-backups`.
- The VPC `wamn`, its subnet `wamn-us-central1` and the node service account `wamn-nodes`.
- The Cloud DNS zone `wamn-dev` and its records.
- The private Cloud DNS zones `wamn-kms`, `wamn-registry`, `wamn-storage` and `wamn-sts` on network `wamn`.
- The global address, Certificate Manager certificate and map `wamn-edge`, and DNS authorization `wamn-dev`.
- For org `dkk`: the Certificate Manager certificate, map entry and DNS authorization `org-dkk`, the CNAME `_acme-challenge.dkk.wamn.dev.` and the A records `dkk.wamn.dev.` and `*.dkk.wamn.dev.`.
- The Cloud KMS keys `platform` and `dkk--prod` in key ring `wamn`, with their grants. The deploy commands created them on 2027-01-01.
- The web bucket grants for the agent (owner input 9).
- The Google Sheets API `sheets.googleapis.com`, the BigQuery API `bigquery.googleapis.com` and the BigQuery dataset `wamn_test` in location `US`.
- The Google service account `wamn-sheets-test`. It has `roles/bigquery.jobUser` on the project and `roles/bigquery.dataEditor` on the dataset `wamn_test`.
  It also has `roles/storage.objectUser` on one test bucket.
  The `google_sheets` journey also uses a spreadsheet in the owner's Drive.

### Google journey account

The owner does these steps. The `wamn-agent` account lacks the permissions `serviceusage.services.enable`, `iam.serviceAccountKeys.list` and `iam.serviceAccounts.delete`.
A service account cannot create a spreadsheet in its own Drive. [Google explains why](https://developers.google.com/workspace/drive/api/guides/handle-errors). Service accounts have no Drive storage and cannot own files.

1. Enable the Sheets API with `gcloud services enable sheets.googleapis.com --project wamn-dev`.
2. Create one key for `wamn-sheets-test@wamn-dev.iam.gserviceaccount.com` into a private directory outside the repository.
3. Set `WAMN_GOOGLE_KEY_FILE` to the full path of the key file.
4. Create one spreadsheet in your own Drive. Share it with `wamn-sheets-test@wamn-dev.iam.gserviceaccount.com` as Editor.
5. Set `WAMN_GOOGLE_SHEET_ID` to the spreadsheet ID. Do not commit the ID.

Each run overwrites `A1:B2`. Keep the account, key and spreadsheet for later runs.

BigQuery uses the same service account and key. The owner does these steps too.

1. Enable the BigQuery API with `gcloud services enable bigquery.googleapis.com --project wamn-dev`.
2. Create the dataset `wamn_test` in location `US`.
3. Give the service account `roles/bigquery.jobUser` on the project, so that it can run queries.
4. Give the service account `roles/bigquery.dataEditor` on the dataset `wamn_test` only, so that it can create, change and drop tables there.

A check creates a table with a random name in `wamn_test` and drops it at the end. Keep the dataset.
See [BigQuery through the HTTPS package](../../packages/integrations/https/README.md#bigquery) for the connection and the calls.

The check of a client-owned Cloud Storage bucket uses the same service account and key. The owner does these steps too.

1. Create one bucket with uniform bucket-level access and without public access. Do not commit its name.
2. Give the service account the role Storage Object User, `roles/storage.objectUser`, on this bucket only.

A check writes under a prefix with a random name and deletes everything under that prefix at the end. Keep the bucket.
See [project integrations and environment connections](deployment.md#project-integrations-and-environment-connections) for the connection.

The agent reads the key file only through `WAMN_GOOGLE_KEY_FILE`. It does not copy, print, change or delete the file.

Run the following project setup commands as the owner. Pass `--project wamn-dev` to select the project.

Enable the APIs. Project IAM bindings need the Cloud Resource Manager API.

```bash
gcloud services enable --project wamn-dev \
  compute.googleapis.com container.googleapis.com storage.googleapis.com \
  artifactregistry.googleapis.com iam.googleapis.com cloudquotas.googleapis.com \
  billingbudgets.googleapis.com cloudbilling.googleapis.com pubsub.googleapis.com \
  cloudfunctions.googleapis.com run.googleapis.com cloudbuild.googleapis.com \
  eventarc.googleapis.com cloudscheduler.googleapis.com logging.googleapis.com \
  dns.googleapis.com certificatemanager.googleapis.com cloudresourcemanager.googleapis.com
```

### Compute quotas

The table lists the effective `us-central1` limits on 2026-12-11.

| Quota | Limit |
| --- | ---: |
| `CPUS` | 48 vCPUs |
| `E2_CPUS` | 72 vCPUs |
| `SSD_TOTAL_GB` | 500 GB |
| `DISKS_TOTAL_GB` | 200 GiB |

E2 uses the shared regional `CPUS` quota. Read the global `CPUS_ALL_REGIONS` limit as well.
The [three role pools](#node-pools-for-node-roles) are for the benchmarks only. They need 44 of the 48 regional `CPUS` and 300 GB of boot disks.
The three JetStream stores add 60 GB to the quota usage. With three default nodes still active, these disks use 510 GB.
On a fresh benchmark cluster, [resize the default pool to zero](#node-pools-for-node-roles) before platform deployment.
Allow quota for the database, resolver claims, and other attached disks.
Both `pd-balanced` and `pd-ssd` count against `SSD_TOTAL_GB`. Standard disks count against `DISKS_TOTAL_GB`. [Compute Engine quotas](https://docs.cloud.google.com/compute/resource-usage)

Read the current limits and usage before you create or change pools.

```bash
gcloud compute regions describe us-central1 --project=wamn-dev \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com --format=json |
  jq '.quotas[] | select(.metric | IN("CPUS", "E2_CPUS", "SSD_TOTAL_GB", "DISKS_TOTAL_GB"))'
gcloud compute project-info describe --project=wamn-dev \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com --format=json |
  jq '.quotas[] | select(.metric == "CPUS_ALL_REGIONS")'
```

If a quota preference is missing, the owner can create it with the limits below.
Set `OWNER_ACCOUNT` and `OWNER_EMAIL` to the owner's login and email.
Google requires `--allow-high-percentage-quota-decrease` for a decrease of more than 10 percent.

```bash
lower() {
  gcloud beta quotas preferences create --project=wamn-dev --account="$OWNER_ACCOUNT" \
    --service=compute.googleapis.com --quota-id="$1" --preferred-value="$2" \
    --preference-id="$3" --email="$OWNER_EMAIL" \
    --justification="wamn-dev test deployment cost cap" --allow-high-percentage-quota-decrease \
    "${@:4}"
}
lower CPUS-per-project-region 48 wamn-cpus-us-central1 --dimensions=region=us-central1
lower STATIC-ADDRESSES-per-project 1 wamn-global-static-addresses
lower DISKS-TOTAL-GB-per-project-region 200 wamn-disks-us-central1 --dimensions=region=us-central1
lower SSD-TOTAL-GB-per-project-region 500 wamn-ssd-us-central1 --dimensions=region=us-central1
gcloud beta quotas preferences list --project=wamn-dev --account="$OWNER_ACCOUNT" \
  --format='value(quotaId,quotaConfig.grantedValue)'
```

For an existing balanced disk cap, set `SSD_CAP_GIB` to the required limit. [Quota update reference](https://docs.cloud.google.com/sdk/gcloud/reference/beta/quotas/preferences/update)

```bash
gcloud beta quotas preferences update wamn-ssd-us-central1 --project=wamn-dev --account="$OWNER_ACCOUNT" \
  --service=compute.googleapis.com --quota-id=SSD-TOTAL-GB-per-project-region --dimensions=region=us-central1 \
  --preferred-value="${SSD_CAP_GIB:?set the desired cap in GiB}" --email="$OWNER_EMAIL" \
  --justification="wamn-dev balanced disk capacity"
```

### Network and node service account

Make the network and the node service account.
GKE uses `wamn-nodes` to [pull container images](https://docs.cloud.google.com/kubernetes-engine/docs/concepts/workload-identity), including Job images.
Enable the GKE metadata server on each node pool for Workload Identity.

For GCP envelope encryption, enable Cloud KMS as in [owner input 4](#1-owner-inputs).
Enable Private Google Access on the node subnet.
The host's Cloud KMS egress rule allows TCP port 443 only in the restricted Google API range `199.36.153.4/30`.
The host and environment worker registry egress rules allow the same range and port.
Control also permits public HTTPS. Pod network policies do not govern node image pulls.
The org installer sets `gcpEncryption` for Cloud KMS, and the platform value `registryEgress` sets the registry range.
[Org chart inputs](../../crates/platform-install/src/org.rs) and [platform chart values](../../deploy/charts/platform/README.md) describe these rules.
Control and hosts use `gcpEncryption` for metadata access.
When GKE supplies registry credentials through metadata, `networkPolicy.gcpMetadata` enables `allow-worker-to-gcp-metadata` in the `env-boundary` chart.
These policies, the edge and the default project database policy for `gcs` allow four metadata destinations.
They allow TCP ports 80 and 8080 at `169.254.169.254/32` and 988 and 987 at `169.254.169.252/32`.
The edge and project backups reach Cloud Storage through `199.36.153.4/30` on TCP port 443.
`objectStore.egress` replaces the [backup defaults](backup-and-recovery.md#backup-egress). The system database has no egress policy in `platform`.

On GCP the edge accepts traffic only from `130.211.0.0/22` and `35.191.0.0/16` on its container and health ports.
Its outbound policy keeps the destinations allowed on kind and adds metadata, Cloud Storage and NodeLocal DNSCache on TCP and UDP port 53.

The `wamn-registry-helper` ConfigMap uses the same `credHelpers` entry for the registry host as the org chart.
The environment refresh Job mounts this ConfigMap on GKE and still mounts the `wamn-registry-pull` Secret on kind.
The worker metadata policy and ConfigMap both exist in `dkk--prod`.
GKE runs NodeLocal DNSCache, and with provider `gcp`, the org and environment `allow-dns` policies allow traffic to `kube-system` pods with `k8s-app=node-local-dns` on port 53.
[Private Google Access](https://docs.cloud.google.com/vpc/docs/configure-private-google-access) and [GKE network policies](https://docs.cloud.google.com/kubernetes-engine/docs/how-to/network-policy) describe this configuration.

```bash
gcloud compute networks create wamn --project wamn-dev --subnet-mode=custom
gcloud compute networks subnets create wamn-us-central1 --project wamn-dev \
  --network wamn --region us-central1 --range 10.10.0.0/24 \
  --enable-private-ip-google-access \
  --secondary-range pods=10.20.0.0/16,services=10.30.0.0/20
gcloud iam service-accounts create wamn-nodes --project wamn-dev --display-name="wamn GKE nodes"
NSA=wamn-nodes@wamn-dev.iam.gserviceaccount.com
for role in roles/logging.logWriter roles/monitoring.metricWriter
do
  gcloud projects add-iam-policy-binding wamn-dev --member=serviceAccount:$NSA --role=$role --condition=None
done
```

<a id="private-dns-zones"></a>

The `wamn` network has four private DNS zones for Cloud KMS, Artifact Registry, Cloud Storage and Security Token Service.
The zone `wamn-kms` serves `cloudkms.googleapis.com`.
The zone `wamn-registry` serves `pkg.dev` and `*.pkg.dev`.
The agent reconstructed the KMS and Artifact Registry commands from the DNS answers below. The owner must make sure that they match the zones.

As the owner, inspect all four zones and their records. Keep matching resources. Run only the commands for missing resources.

```bash
(
  set -e
  gcloud dns managed-zones create wamn-kms --project wamn-dev --visibility=private --networks=wamn \
    --dns-name=cloudkms.googleapis.com. --description="Cloud KMS through restricted.googleapis.com"
  gcloud dns record-sets create cloudkms.googleapis.com. --project wamn-dev --zone=wamn-kms --type=A --ttl=300 \
    --rrdatas=199.36.153.4,199.36.153.5,199.36.153.6,199.36.153.7
  gcloud dns managed-zones create wamn-registry --project wamn-dev --visibility=private --networks=wamn \
    --dns-name=pkg.dev. --description="Artifact Registry through restricted.googleapis.com"
  gcloud dns record-sets create pkg.dev. --project wamn-dev --zone=wamn-registry --type=A --ttl=300 \
    --rrdatas=199.36.153.4,199.36.153.5,199.36.153.6,199.36.153.7
  gcloud dns record-sets create '*.pkg.dev.' --project wamn-dev --zone=wamn-registry --type=CNAME --ttl=300 --rrdatas=pkg.dev.
)
```

Before you apply the policies, create any missing zones for Cloud Storage and Security Token Service.
The agent created `wamn-sts` for `sts.googleapis.com` on 2027-01-02.
Control uses this endpoint for the [token exchange](../architecture/control.md#registry-access).
The agent created `wamn-storage` on 2027-01-01.
The edge, backups and web files on Google need private DNS because the policies no longer allow public Cloud Storage addresses.
This zone changes DNS answers for every client in the `wamn` network.
That includes the collector and nodes that pull image layers from Cloud Storage.

```bash
gcloud dns managed-zones create wamn-storage --project wamn-dev --visibility=private --networks=wamn \
  --dns-name=storage.googleapis.com. --description="Cloud Storage through restricted.googleapis.com"
gcloud dns record-sets create storage.googleapis.com. --project wamn-dev --zone=wamn-storage --type=A --ttl=300 \
  --rrdatas=199.36.153.4,199.36.153.5,199.36.153.6,199.36.153.7
gcloud dns record-sets create '*.storage.googleapis.com.' --project wamn-dev --zone=wamn-storage --type=CNAME --ttl=300 --rrdatas=storage.googleapis.com.
gcloud dns managed-zones create wamn-sts --project wamn-dev --visibility=private --networks=wamn \
  --dns-name=sts.googleapis.com. --description="Security Token Service through restricted.googleapis.com"
gcloud dns record-sets create sts.googleapis.com. --project wamn-dev --zone=wamn-sts --type=A --ttl=300 \
  --rrdatas=199.36.153.4,199.36.153.5,199.36.153.6,199.36.153.7
```

Create the platform repository. Grant read access to the node service account. Create the web bucket.

```bash
gcloud artifacts repositories create wamn --project wamn-dev --location us-central1 \
  --repository-format=docker --description="wamn images and OCI artifacts"
gcloud artifacts repositories add-iam-policy-binding wamn --project wamn-dev --location us-central1 \
  --member serviceAccount:$NSA --role roles/artifactregistry.reader
gcloud storage buckets create gs://wamn-dev-web --project wamn-dev \
  --location us-central1 --uniform-bucket-level-access
```

If the owner applies the file bucket policy, it aborts incomplete multipart uploads after one day. [File bucket policy](../../deploy/gcp/file-bucket-lifecycle.json)

Apply the agent's web upload grant in owner input 9.

Make the cost guard. The source is in `deploy/gcp/guard`, and its `config.json` names the project, the zone, the cluster and the state bucket. Run its test first:

```bash
(cd deploy/gcp/guard && python3 -m unittest)
```

Make the topic, the service account and its two grants:

```bash
gcloud pubsub topics create wamn-guard --project wamn-dev
gcloud iam service-accounts create wamn-guard --project wamn-dev --display-name="wamn cost guard"
gcloud iam roles create wamnGuard --project wamn-dev --title="wamn cost guard" \
  --description="Read cluster wamn and set its node pool sizes" --stage=GA \
  --permissions=container.clusters.get,container.clusters.update,container.operations.get
SA=wamn-guard@wamn-dev.iam.gserviceaccount.com
gcloud projects add-iam-policy-binding wamn-dev --member=serviceAccount:$SA \
  --role=projects/wamn-dev/roles/wamnGuard --condition=None
gcloud projects add-iam-policy-binding wamn-dev --member=serviceAccount:$SA \
  --role=roles/billing.projectManager --condition=None
```

The guard reads and writes `guard/state.json` in `gs://wamn-dev-tofu-state`.
Grant `$SA` the `roles/storage.objectUser` role on that bucket.
Use the `guard-state` condition to limit access to objects under `guard/`.
Deploy the function.
The Pub/Sub trigger calls it as the same service account, which needs the invoker role on the function.
The grant takes about a minute to apply. Until then, the log shows `403` responses.

```bash
gcloud functions deploy wamn-guard --gen2 --project wamn-dev --region us-central1 \
  --runtime python314 --source deploy/gcp/guard --entry-point on_message \
  --trigger-topic wamn-guard --service-account $SA --trigger-service-account $SA --quiet
gcloud run services add-iam-policy-binding wamn-guard --project wamn-dev \
  --region us-central1 --member=serviceAccount:$SA --role=roles/run.invoker
```

Make the budget that sends its threshold messages to the topic, and the daily job. The job sends `{"action":"scale-to-zero"}`:

```bash
gcloud billing budgets create --billing-account=01E392-13CC0D-277806 \
  --billing-project=wamn-dev --display-name="wamn-dev" --budget-amount=150USD \
  --filter-projects=projects/wamn-dev \
  --threshold-rule=percent=0.5 --threshold-rule=percent=0.9 --threshold-rule=percent=1.0 \
  --notifications-rule-pubsub-topic=projects/wamn-dev/topics/wamn-guard \
  --credit-types-treatment=exclude-all-credits
gcloud scheduler jobs create pubsub wamn-guard --project wamn-dev --location us-central1 \
  --schedule="0 3 * * *" --time-zone="America/New_York" --topic=wamn-guard \
  --message-body='{"action":"scale-to-zero"}'
```

Run the daily job once, and read the guard log:

```bash
gcloud scheduler jobs run wamn-guard --project wamn-dev --location us-central1
gcloud logging read 'resource.type="cloud_run_revision" AND resource.labels.service_name="wamn-guard"' \
  --project wamn-dev --freshness=10m --format="value(timestamp,textPayload)"
```

Make sure that they exist:

```bash
gcloud artifacts repositories list --project wamn-dev --location us-central1
gcloud storage buckets list --project wamn-dev --format="value(name)"
gcloud compute networks subnets list --project wamn-dev --network wamn
```

### Test private DNS from the cluster

The agent tested cluster `wamn` on 2026-12-06 and added Cloud Storage on 2027-01-01. Neither run included Security Token Service.
After you create the cluster, run the DNS and HTTPS tests before you deploy the platform.
Use the agent credentials above.
Set and export `KUBECONFIG` for cluster `wamn`.
Use one temporary pod for the DNS lookups and HTTPS requests.
Stop if a command fails.

```bash
kubectl -n default run restricted-api-test --image=curlimages/curl --restart=Never --rm -i --quiet \
  --command -- sh -euc '
    sleep 3
    expected=$(printf "199.36.153.%s\n" 4 5 6 7)
    while read -r host path status
    do
      addresses=$(nslookup "$host." | awk "/^Name:/ {found=1} found && /^Address:/ {print \$2}" | sort -u)
      test "$addresses" = "$expected"
      answer=$(curl -sS --max-time 15 -o /dev/null \
        -w "HTTP %{http_code} ssl_verify %{ssl_verify_result} remote %{remote_ip}" "https://$host$path")
      printf "%s %s\n" "$host" "$answer"
      printf "%s\n" "$answer" | grep -Eq "^HTTP $status ssl_verify 0 remote 199[.]36[.]153[.][4-7]$"
    done <<END
cloudkms.googleapis.com / 404
us-central1-docker.pkg.dev /v2/ 401
storage.googleapis.com / 400
wamn-dns-test.storage.googleapis.com / 404
sts.googleapis.com / [24][0-9][0-9]
END
  '
```

Without the first `sleep`, `kubectl` can attach too late and lose the first lines.
The name `wamn-dns-test` is not a bucket. Its HTTP 404 shows that a bucket hostname reaches Cloud Storage.
The Security Token Service check accepts HTTP 2xx or 4xx. It checks DNS and TLS without requesting a token.
On 2027-01-01, the four names in that run resolved to the four restricted addresses and returned the expected status.

On 2026-12-06, the pod ran on a node with a public address.
The DNS lookup returned `199.36.153.4`, `199.36.153.5`, `199.36.153.6`, and `199.36.153.7` for `cloudkms.googleapis.com`.
The lookup returned `pkg.dev` as the CNAME, or DNS alias, for `us-central1-docker.pkg.dev`.
The name `pkg.dev` returned the same four addresses.
The Cloud KMS request returned HTTP 404 from `199.36.153.4`.
The Artifact Registry request returned HTTP 401 from `199.36.153.7`.
Both TLS connections reported `ssl_verify 0`, which means that curl accepted the certificates.

<a id="gke-platform-tests"></a>

After you deploy the platform, run the identity, image pull, and trace tests below.
Delete one identity pod after you make sure that its Deployment will replace it.
Leave NATS and the database running.
If the replacement lands on a node that already holds the image, the kubelet uses the local copy.

```bash
kubectl -n platform get pods -l app.kubernetes.io/name=wamn-identity -o wide
read -r -p 'Identity pod to replace: ' IDENTITY_POD
kubectl -n platform delete pod "$IDENTITY_POD"
```

Read the identity image reference. List the image references on each node.

```bash
IMAGE=$(kubectl -n platform get deployment identity -o jsonpath='{.spec.template.spec.containers[0].image}')
printf '%s\n' "$IMAGE"
kubectl get nodes -o custom-columns='NAME:.metadata.name,IMAGES:.status.images[*].names[*]'
```

If all nodes have that digest, choose an uncached digest from the same Artifact Registry repository as the identity image.
Use an image that accepts `--help`. Set `IMAGE` to its full digest reference.
Choose a node that lacks the exact digest in `IMAGE`.
The test pod reported `Pulling image` and `Successfully pulled image`.
Require the `Successfully pulled image` event before you delete the test pod.

```bash
read -r -p 'Node without the test image digest: ' NODE
kubectl -n default run registry-pull-test --image="$IMAGE" --image-pull-policy=IfNotPresent \
  --restart=Never --overrides="{\"spec\":{\"nodeName\":\"$NODE\"}}" -- --help &&
  kubectl -n default wait --for=jsonpath='{.status.phase}'=Succeeded pod/registry-pull-test --timeout=120s &&
  kubectl -n default describe pod registry-pull-test | grep -F 'Successfully pulled image' &&
  kubectl -n default delete pod registry-pull-test
```

If a failed pull or cache hit leaves the test pod in place, record its events.
Use `kubectl -n default describe pod registry-pull-test`.
Delete the test pod with `kubectl -n default delete pod registry-pull-test`. Rerun the test.

Wait for the replacement identity pod to become ready. Make sure that it logs `identity listening`.
At startup, `IdentityService::connect` calls `nats::start`, which uses Cloud KMS to open the stored NATS keys before identity logs that line.
[Identity startup](../../services/identity-service/src/lib.rs) and [NATS startup](../../services/identity-service/src/nats.rs) show this sequence.

```bash
kubectl -n platform get pods -l app.kubernetes.io/name=wamn-identity -o wide
read -r -p 'Replacement identity pod: ' REPLACEMENT_POD
(
  set -e -o pipefail
  kubectl -n platform wait --for=condition=Ready "pod/$REPLACEMENT_POD" --timeout=120s
  kubectl -n platform logs "$REPLACEMENT_POD" | grep -F 'identity listening'
  kubectl -n platform port-forward "pod/$REPLACEMENT_POD" 8443:8443
)
```

In a second terminal, export `CLOUDSDK_CONFIG` for the agent. Send requests to identity through the port forward.
The test requires 100 HTTP 200 responses before it looks for a new trace object.
After the last response, the test polls for an object newer than the test start for up to three minutes.
If Google Cloud refuses the listing, stop and report the missing permission.

```bash
export CLOUDSDK_CONFIG=$HOME/.config/gcloud-wamn-agent
(
  set -e
  started=$(date -u +%Y-%m-%dT%H:%M:%SZ)
  printf '%s\n' "$started"
  for request in {1..100}
  do
    status=$(curl -ksS --max-time 15 -o /dev/null -w '%{http_code}' https://localhost:8443/.well-known/jwks.json)
    test "$status" = 200
  done
  timeout 180s bash -s -- "$started" <<'BASH'
set -e
started=$1
while :
do
  objects=$(gcloud storage ls --long --recursive gs://wamn-dev-otel --project wamn-dev \
    --account=wamn-agent@wamn-dev.iam.gserviceaccount.com)
  if printf '%s\n' "$objects" | awk -v started="$started" \
    '$2 > started && $3 ~ /^gs:\/\/[^/]+\/traces\// {print; found=1} END {exit !found}'
  then
    break
  fi
  sleep 10
done
BASH
)
```

Stop the port forward in the first terminal with Ctrl+C.

### Set up the edge address and certificate

The agent runs the commands in this subsection and the next. [Who runs these commands](#who-runs-these-commands)

Run each create command only if its resource is missing.
If DNS authorization `wamn-dev` is missing, create it.

```bash
gcloud certificate-manager dns-authorizations create wamn-dev --project wamn-dev \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com --domain=wamn.dev
```

Read the DNS authorization before you change DNS records.

```bash
DNS_RECORD=$(gcloud certificate-manager dns-authorizations describe wamn-dev --project wamn-dev \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com \
  --format='value(dnsResourceRecord.name,dnsResourceRecord.type,dnsResourceRecord.data)')
read -r RECORD_NAME RECORD_TYPE RECORD_DATA <<< "$DNS_RECORD"
```

Keep the `_acme-challenge.wamn.dev.` CNAME that matches the authorization. Certificate Manager uses it to renew the certificate. [DNS authorization](https://docs.cloud.google.com/certificate-manager/docs/domain-authorization)
If the returned DNS record is missing, publish it.

```bash
gcloud dns record-sets create "$RECORD_NAME" --project wamn-dev --zone=wamn-dev \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com \
  --type="$RECORD_TYPE" --ttl=300 --rrdatas="$RECORD_DATA"
```

On 2026-12-06, the agent did a one-time cleanup of old A records for `control.wamn.dev.`, `receiving.wamn.dev.`, and `wms.wamn.dev.`.
The agent also removed the old `_acme-challenge_<suffix>` CNAME in that cleanup.

Reserve the global IPv4 address and save it for the control DNS record.

```bash
gcloud compute addresses create wamn-edge --project wamn-dev \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com --global --ip-version=IPV4
EDGE_ADDRESS=$(gcloud compute addresses describe wamn-edge --project wamn-dev \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com --global --format='value(address)')
```

Create the certificate and map. Add one map entry for `wamn.dev` and one for `*.wamn.dev`.

```bash
gcloud certificate-manager certificates create wamn-edge --project wamn-dev \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com \
  --domains='wamn.dev,*.wamn.dev' --dns-authorizations=wamn-dev
gcloud certificate-manager maps create wamn-edge --project wamn-dev \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com
gcloud certificate-manager maps entries create apex --project wamn-dev \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com \
  --map=wamn-edge --hostname=wamn.dev --certificates=wamn-edge
gcloud certificate-manager maps entries create wildcard --project wamn-dev \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com \
  --map=wamn-edge --hostname='*.wamn.dev' --certificates=wamn-edge
```

Compare the address in the current `control.wamn.dev.` A record with `$EDGE_ADDRESS`.

```bash
gcloud dns record-sets list --project wamn-dev --zone=wamn-dev \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com \
  --name=control.wamn.dev. --type=A --format='value(rrdatas)'
```

If the A record is missing, create it.

```bash
gcloud dns record-sets create control.wamn.dev. --project wamn-dev --zone=wamn-dev \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com \
  --type=A --ttl=300 --rrdatas="$EDGE_ADDRESS"
```

If the A record differs from `$EDGE_ADDRESS`, update it. [Cloud DNS update](https://docs.cloud.google.com/sdk/gcloud/reference/dns/record-sets/update)

```bash
gcloud dns record-sets update control.wamn.dev. --project wamn-dev --zone=wamn-dev \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com \
  --type=A --rrdatas="$EDGE_ADDRESS"
```

Run this command until `managed.state` shows `ACTIVE`.
On 2026-12-06, the certificate became active in about 25 minutes.

```bash
gcloud certificate-manager certificates describe wamn-edge --project wamn-dev \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com \
  --format='yaml(managed.state,sanDnsnames)'
```

### Create the GKE cluster

Create the cluster and load its credentials into the selected kubeconfig.

```bash
gcloud container clusters create wamn --project wamn-dev --zone=us-central1-a \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com \
  --release-channel=regular --network=wamn --subnetwork=wamn-us-central1 \
  --enable-ip-alias --cluster-secondary-range-name=pods --services-secondary-range-name=services \
  --workload-pool=wamn-dev.svc.id.goog --workload-metadata=GKE_METADATA \
  --service-account=wamn-nodes@wamn-dev.iam.gserviceaccount.com \
  --num-nodes=3 --machine-type=e2-standard-2 --disk-type=pd-balanced --disk-size=50 \
  --logging=SYSTEM --monitoring=SYSTEM --no-enable-managed-prometheus \
  --gateway-api=standard --enable-dataplane-v2 --no-enable-autoscaling
gcloud container clusters get-credentials wamn --project wamn-dev --zone=us-central1-a \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com
```

All workload telemetry must pass through the WAMN OpenTelemetry collector because it removes URL queries.
For an existing cluster, the owner sets system monitoring and disables managed Prometheus.

```bash
gcloud container clusters update wamn --project wamn-dev --zone=us-central1-a --monitoring=SYSTEM
gcloud container clusters update wamn --project wamn-dev --zone=us-central1-a --disable-managed-prometheus
```

After GKE creates the cluster, the owner grants access to the collector and the edge before platform deployment. [Owner inputs 5 and 8](#1-owner-inputs)

The GKE check of 2027-01-01 used the same command with `--num-nodes=5`. Creation took 431 seconds, with GKE `1.36.6-gke.1146000`.
On 2026-12-06, cluster creation took 438 seconds. [GKE version and cluster measurements](deployment.md#google-cloud-platform)

### Cluster logging

The `wamn` cluster uses `SYSTEM` and `WORKLOAD` logging as of 2026-12-11.
Cloud Logging stores every container log. The `wamn-agent` account lacks `logging.sinks.update`, so the project has no exclusion for these logs (`wamn-aug53`).
After the run 14 report is published, turn off workload logging and keep system logging.

```bash
gcloud container clusters update wamn --project=wamn-dev --zone=us-central1-a \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com --logging=SYSTEM
```

### Node pools for node roles

These pools use 44 CPUs and are for the benchmarks only. Every other cluster keeps its nodes in `default-pool` with `nodeRoles: false`.
For a benchmark, use one E2 node pool for each node role. [Node roles](deployment.md#node-roles)

| Pool | Nodes | Machine type | Label | Taint |
| --- | --- | --- | --- | --- |
| `database` | 1 | `e2-standard-16` | `wamn.dev/role=database` | `wamn.dev/role=database:NoSchedule` |
| `host` | 2 | `e2-standard-8` | `wamn.dev/role=host` | `wamn.dev/role=host:NoSchedule` |
| `platform` | 3 | `e2-standard-4` | `wamn.dev/role=platform` | None |

Each pool uses a 50 GB `pd-balanced` boot disk per node. Autoscaling stays off.
The environment sets `host_pods: 4`. Two host pods run on each host node.
The host Deployment has no pod anti-affinity, topology spread constraints, or host ports.
On a new cluster, use the following command for `database`.
For `host` and `platform`, use the name, node count, machine type, and label from the table.
For `host`, set its taint from the table. For `platform`, omit `--node-taints`.

```bash
gcloud container node-pools create database --cluster=wamn --project wamn-dev --zone=us-central1-a \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com \
  --machine-type=e2-standard-16 --num-nodes=1 --no-enable-autoscaling \
  --service-account=wamn-nodes@wamn-dev.iam.gserviceaccount.com --workload-metadata=GKE_METADATA \
  --disk-type=pd-balanced --disk-size=50 \
  --node-labels=wamn.dev/role=database --node-taints=wamn.dev/role=database:NoSchedule
```

On a fresh benchmark cluster, create the role pools and wait for their nodes to be Ready.
Before creating platform claims, resize `default-pool` to zero.

```bash
gcloud container clusters resize wamn --project=wamn-dev --zone=us-central1-a \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com --node-pool=default-pool --num-nodes=0
```

Wait for the system pods to recover on the platform nodes.
Set `nodeRoles: true` in `platform-gcp.yaml`. Then deploy the platform and run the rollout. [Node roles](deployment.md#node-roles)

#### Change a pool's machine type

Use a maintenance window outside the daily guard. Change one pool at a time.
If a pool hosts the project database, hibernate the database first.
The CloudNativePG PodDisruptionBudget blocks a drain while the database runs.
Set `DB_NAMESPACE` and `DB_CLUSTER` to the database namespace and Cluster name.

```bash
kubectl --context=gke_wamn-dev_us-central1-a_wamn -n "$DB_NAMESPACE" \
  annotate cluster.postgresql.cnpg.io "$DB_CLUSTER" cnpg.io/hibernation=on --overwrite
```

Wait for CloudNativePG to stop the database pods before you resize the pool.
Set `POOL`, `MACHINE_TYPE`, and `NODE_COUNT` from the pool table.
Run each command in order. Wait for the pool to reach zero before you change its machine type.
This replaces the nodes without a spare node.

```bash
gcloud container clusters resize wamn --project=wamn-dev --zone=us-central1-a \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com --node-pool="$POOL" --num-nodes=0
gcloud container node-pools update "$POOL" --cluster=wamn --project=wamn-dev --zone=us-central1-a \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com --machine-type="$MACHINE_TYPE"
gcloud container clusters resize wamn --project=wamn-dev --zone=us-central1-a \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com --node-pool="$POOL" --num-nodes="$NODE_COUNT"
```

Wait for the replacement nodes to be Ready.
If you are [moving the project database disk](#move-the-project-database-to-ssd), keep the database hibernated until the claim is ready.
Otherwise, if you hibernated the database, set `cnpg.io/hibernation=off` and wait for its primary to be Ready.

### Create the cluster again after the delete of 2026-12-12

With the owner's approval, the agent deleted the cluster `wamn` and the VM `wamn-bench-client` on 2026-12-12.
Keep the project, repositories, budget, service accounts, network, [private DNS zones](#private-dns-zones), edge address and certificate.
Before deployment, [test private DNS](#test-private-dns-from-the-cluster) from the new cluster.
Before the delete, the cluster had GKE 1.36.4-gke.2377003 on the regular channel and these pools.

| Pool | Nodes | Machine type | Label | Taint |
| --- | --- | --- | --- | --- |
| `database` | 1 | `e2-standard-16` | `wamn.dev/role=database` | `wamn.dev/role=database:NoSchedule` |
| `host` | 2 | `e2-standard-8` | `wamn.dev/role=host` | `wamn.dev/role=host:NoSchedule` |
| `platform` | 3 | `e2-standard-4` | `wamn.dev/role=platform` | None |
| `default-pool` | 0 | `e2-standard-2` | None | None |

Each pool used a 50 GB `pd-balanced` boot disk per node, the `wamn-nodes` service account and `GKE_METADATA`. Autoscaling was off.
The regional CPU quota is 48. The pools use 44 CPUs and are for the benchmarks only. Before you create `database`, resize `default-pool` to 0.

Use `CLOUDSDK_CONFIG=~/.config/gcloud-wamn-agent` and your own kubeconfig. Run `gcloud auth list` first.
Create the cluster with the command in [Create the GKE cluster](#create-the-gke-cluster). Then run these commands in order.

```bash
A="--account=wamn-agent@wamn-dev.iam.gserviceaccount.com --project=wamn-dev"
NODE="--service-account=wamn-nodes@wamn-dev.iam.gserviceaccount.com --workload-metadata=GKE_METADATA --disk-type=pd-balanced --disk-size=50 --no-enable-autoscaling"
gcloud container node-pools create platform --cluster=wamn --zone=us-central1-a $A $NODE \
  --machine-type=e2-standard-4 --num-nodes=3 --node-labels=wamn.dev/role=platform
gcloud container node-pools create host --cluster=wamn --zone=us-central1-a $A $NODE \
  --machine-type=e2-standard-8 --num-nodes=2 --node-labels=wamn.dev/role=host \
  --node-taints=wamn.dev/role=host:NoSchedule
gcloud container clusters resize wamn --zone=us-central1-a $A --node-pool=default-pool --num-nodes=0 --quiet
gcloud container node-pools create database --cluster=wamn --zone=us-central1-a $A $NODE \
  --machine-type=e2-standard-16 --num-nodes=1 --node-labels=wamn.dev/role=database \
  --node-taints=wamn.dev/role=database:NoSchedule
gcloud container clusters get-credentials wamn --zone=us-central1-a $A
```

The delete left nine volume disks in us-central1-a with no users. With the owner's approval, the agent deleted all nine on 2026-12-12. The project then had no disks.

| Disk | Size | Type | Claim before the delete |
| --- | --- | --- | --- |
| `pvc-b136a774-3cb0-4d67-a0bb-de40f8187b20` | 100 GB | pd-ssd | `dkk--prod/wamn-pg-9246d3270870ec7ab5140edc411acf4e-1` |
| `pvc-1d624d0d-ecd5-4492-83e0-2ac7b8a147f7` | 10 GB | pd-balanced | `platform/wamn-pg-1` |
| `pvc-5d4af9ef-eb41-4073-9916-a7112a691d06` | 20 GB | pd-balanced | `platform/wamn-nats-js-wamn-nats-0` |
| `pvc-92cabe6c-08fa-4e15-ae0d-686fa6e6d650` | 20 GB | pd-balanced | `platform/wamn-nats-js-wamn-nats-1` |
| `pvc-ce5e6e76-f26b-405d-8735-5918719f4deb` | 20 GB | pd-balanced | `platform/wamn-nats-js-wamn-nats-2` |
| `pvc-e47b7e67-bff8-4f31-ba6b-d1205fbb78cd` | 1 GB | pd-balanced | `platform/wamn-nats-resolver-wamn-nats-0` |
| `pvc-ac073b04-34f6-46a9-9215-bbb70ef6115b` | 1 GB | pd-balanced | `platform/wamn-nats-resolver-wamn-nats-1` |
| `pvc-cacedc5c-6fa3-48d4-bfd7-efedb4856ce5` | 1 GB | pd-balanced | `platform/wamn-nats-resolver-wamn-nats-2` |
| `pvc-5f489529-7ec8-4d96-b982-a317354834e9` | 1 GB | pd-standard | `platform/otel-collector-queue` |

Then install the platform with `nodeRoles: true` and follow the [fresh install procedure](#fresh-install-procedure).
Run 16 used platform 0.1.159, org `dkk` and environment `dkk/prod` with `host_pods: 4`.
The database had a memory request and limit of 8Gi, a CPU request of 500m, and 100Gi on `premium-rwo`.
The run 14 PostgreSQL parameters were then set by hand on the database cluster object. [Run 16 report](inventory-bench-report-2026-12-12-run16.md#values-in-force)

### Owner cleanup

These cleanup items are pending. The agent left the resources in place.

- Firewall rule `wamn-edge-health-check`.
- The images and charts of the GKE check under `us-central1-docker.pkg.dev/wamn-dev/wamn/gcp-proof`.
- The platform UI of the GKE check in `gs://wamn-dev-web/platform-ui/sha256-0fd674f1936e8bbb4f8d68364727b7364f299d3a5a4381b7be61052d9ed6ce67/`.
- The two deleted backup buckets of the GKE check. Cloud Storage keeps them recoverable until 2027-01-31.
- Network `default` and its SSH and RDP firewall rules.
- The unused Google service account `wamn-otel` and its `roles/iam.workloadIdentityUser` binding for `wamn-dev.svc.id.goog[platform/otel-collector]`.
  The account's `roles/storage.objectCreator` and `roles/storage.legacyBucketReader` bindings on `gs://wamn-dev-otel` are also unused.

## 3. Teardown

Get the owner's approval before teardown because it deletes `wamn` and all of its databases.
Keep the project resources from sections 1 and 2.

Before teardown, record the exact backing disk for each target claim in the `wamn` context. [GKE disk identifiers](https://docs.cloud.google.com/kubernetes-engine/docs/how-to/persistent-volumes/preexisting-pd)
For a bound claim with `DISK_ID`, record the disk project, zone, and name from that identifier.
For an older zonal volume with `DISK_NAME`, read the zone from the persistent volume's node affinity.

```bash
kubectl --context=gke_wamn-dev_us-central1-a_wamn get pv \
  -o custom-columns='NAMESPACE:.spec.claimRef.namespace,CLAIM:.spec.claimRef.name,VOLUME:.metadata.name,PHASE:.status.phase,DISK_ID:.spec.csi.volumeHandle,DISK_NAME:.spec.gcePersistentDisk.pdName'
```

Record the load balancer resource names from the Gateway.
Record the edge network endpoint group from the backend health output. [Inspect the edge Gateway](#inspect-the-edge-gateway)
Record the group of the NATS WebSocket route from the health output of the backend service whose name contains `platform-wamn-nats`.
Delete the Gateway while the cluster still runs. Then delete the HTTPRoute and Service.
GKE keeps the network endpoint group while the Service exists. [Prevent leaked network endpoint groups](https://docs.cloud.google.com/kubernetes-engine/docs/how-to/standalone-neg#preventing_leaked_negs)

```bash
kubectl --context=gke_wamn-dev_us-central1-a_wamn -n hosts delete gateway wamn-edge
kubectl --context=gke_wamn-dev_us-central1-a_wamn -n hosts delete httproute wamn-edge
kubectl --context=gke_wamn-dev_us-central1-a_wamn -n hosts delete service wamn-edge
kubectl --context=gke_wamn-dev_us-central1-a_wamn -n platform delete httproute wamn-nats
kubectl --context=gke_wamn-dev_us-central1-a_wamn -n platform delete service wamn-nats
```

The NATS WebSocket route has its own backend service, health check and network endpoint group.
Wait until the forwarding rule and the network endpoint groups for `wamn-edge` and `wamn-nats` disappear from the lists below.
Make sure that the other load balancer resources for the Gateway also disappear.
If this teardown removes the last Gateway that uses the health-check firewall rule, wait for that rule to disappear. [GKE firewall rules](https://docs.cloud.google.com/kubernetes-engine/docs/concepts/firewall-rules)

```bash
gcloud compute forwarding-rules list --project wamn-dev --account=wamn-agent@wamn-dev.iam.gserviceaccount.com
gcloud compute network-endpoint-groups list --project wamn-dev --account=wamn-agent@wamn-dev.iam.gserviceaccount.com
gcloud compute target-https-proxies list --project wamn-dev --account=wamn-agent@wamn-dev.iam.gserviceaccount.com
gcloud compute url-maps list --project wamn-dev --account=wamn-agent@wamn-dev.iam.gserviceaccount.com
gcloud compute backend-services list --project wamn-dev --account=wamn-agent@wamn-dev.iam.gserviceaccount.com
gcloud compute health-checks list --project wamn-dev --account=wamn-agent@wamn-dev.iam.gserviceaccount.com
gcloud compute firewall-rules list --project wamn-dev --account=wamn-agent@wamn-dev.iam.gserviceaccount.com
```

After the Gateway resources disappear, delete the cluster. List the remaining clusters.

```bash
gcloud container clusters delete wamn --project wamn-dev --zone us-central1-a \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com --quiet
gcloud container clusters list --project wamn-dev --account=wamn-agent@wamn-dev.iam.gserviceaccount.com
```

The cluster delete also works while all nodes are off. The Gateway controller runs outside the nodes, so it still removes its load balancer resources.
On 2027-01-01, these resources were gone 159 seconds after the Gateway delete. The cluster delete took 281 seconds.

The disks for each system and project database instance, the data and resolver volumes of each `wamn-nats` member, and `otel-collector-queue` stay after the delete.
See the recorded volume sizes in [Google Cloud platform](deployment.md#google-cloud-platform).
Delete only the recorded disks in `wamn-dev`.
Before each command, set `DISK_NAME` and `DISK_ZONE` to that disk's recorded name and zone.

```bash
gcloud compute disks delete "$DISK_NAME" --project wamn-dev --zone "$DISK_ZONE" \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com --quiet
```

## 4. Platform deployment boundary

GCP and kind share the platform images and the prepared chart contract.
The GCP build also publishes the platform UI. The kind build omits it.
`cargo xtask build-platform` builds and pins the shared images and the role components.
The GCP values file names the web bucket. BuildKit runs on the calling machine.
The prepared chart supplies the pinned control image for the system SQL Job in namespace `platform`.

Use the target's configured registry for platform artifacts.
Loopback registries use HTTP.
[Building](building.md#platform-artifacts) describes artifact production.

[Deployment](deployment.md#local-platform) describes prepared chart deployment, status, access, and cleanup on kind.
The 2026-12-06 run reached control through the public Gateway. The collector wrote a trace object.
Production policies outside this run still need cloud testing.
Use the prepared chart bundle and the cloud credentials described above.
For a fresh benchmark cluster, finish [node pool setup](#node-pools-for-node-roles) before deploying the platform.

Follow the deployment steps to set `registryEgress` and install the prepared bundle. [Google Cloud platform](deployment.md#google-cloud-platform)
The infrastructure chart installs cert-manager.

### Create an org and environment on GKE

Under owner block D, the agent granted Cloud KMS access to control and added the org DNS record.

On 2026-12-06, the agent prepared both namespaces before deploying the local chart bundle.
The first org attempt ran from an older checkout and installed an older org chart.
The invitation Job hit a DNS timeout because the network policies dropped traffic to NodeLocal DNSCache. The charts now allow that traffic.

On the second attempt, identity had no mail configuration and returned HTTP 404.
`wamn org create` returned `Error: Job /apis/batch/v1/namespaces/dkk/jobs/wamn-org-invitation-4s4kq failed`.
Control logged `identity did not accept the invitation for delivery: 404 Not Found`.

The third attempt succeeded after the platform deploy with mail.

The first `wamn env create --env` run returned `environment has no projects`.
After the CLI fix, the agent used the same file to create `dkk/prod` with `prod: true`.

#### Fresh install procedure

Use the [operator login](#operator-permissions) for platform deployment, org creation and environment creation.

1. Make sure that the login has every permission in the [operator permissions](#operator-permissions).
2. Set `ORG` to the org name.
   Steps 5 and 6 create the certificate, DNS records, org repository and grants. Do not create them by hand.
   [Org certificate and addresses](#org-certificate-and-addresses)

   The first rollout to a release with the management address needs one more step for an org that existed before.
   Change each OAuth provider registration to `https://mgmt.<org>.wamn.dev/oauth/callback`. A new org does not need this step.
   Set `WAMN_CONTROL_URL` to `https://mgmt.<org>.wamn.dev`.
   Run `wamn login --url "$WAMN_CONTROL_URL"` to [save a new CLI session](deployment.md#sign-in-with-the-cli).
3. Before you create the first org, [install the platform](deployment.md#gke-platform-values).
   Prepare the `platform` namespace, create the [Resend Secret](#resend), then run one full deploy with `--system-database new`.
   This order works on kind, but we have not run it on GKE yet.
   Keep the exported `HELM_REGISTRY_CONFIG` for org and environment creation.
4. Set `ENV` to the environment name. Create both namespaces and give Helm ownership.
   If a namespace already exists, require both matching Helm release annotations and `app.kubernetes.io/managed-by=Helm`.
   If a command fails, stop.
   Omit the `wamn-registry-pull` Secret and the local environment encryption key. GCP uses Cloud KMS for OAuth encryption.

   ```bash
   ENV_NAMESPACE="$ORG--$ENV"
   (
     set -e
     prepare_namespace() {
       local namespace="$1" release="$2" release_namespace="wamn-helm-$ORG"
       local existing ownership
       existing=$(kubectl get namespace "$namespace" --ignore-not-found -o name)
       if [ -n "$existing" ]; then
         ownership=$(kubectl get namespace "$namespace" \
           -o jsonpath='{.metadata.annotations.meta\.helm\.sh/release-name}{" "}{.metadata.annotations.meta\.helm\.sh/release-namespace}{" "}{.metadata.labels.app\.kubernetes\.io/managed-by}')
         if [ "$ownership" != "$release $release_namespace Helm" ]; then
           printf 'Namespace %s has unexpected Helm ownership. Expected %s/%s with app.kubernetes.io/managed-by=Helm.\n' \
             "$namespace" "$release_namespace" "$release" >&2
           return 1
         fi
         return 0
       fi
       kubectl create -f - <<EOF
   apiVersion: v1
   kind: Namespace
   metadata:
     name: "$namespace"
     labels:
       app.kubernetes.io/managed-by: Helm
     annotations:
       meta.helm.sh/release-name: $release
       meta.helm.sh/release-namespace: $release_namespace
   EOF
     }
     prepare_namespace "$ORG" wamn-org
     prepare_namespace "$ENV_NAMESPACE" "env-boundary-$ENV"
   )
   ```

5. Make sure that `PATH` selects a `wamn` build with the `env create` file fix from commit `254f3d2f3`.
   That build must also include the `org create` fix from commit `b200044b0`.
   Like `wamn platform rollout`, `wamn org create` reads the org chart from the pinned platform bundle.
   It runs from any folder without a checkout. The fix removes the `/usr/local/share/wamn` fallback. [Org creation](../../crates/platform-install/src/org.rs)
   Set `ORG` to the prepared org namespace. Set `OWNER_EMAIL` to the owner's email address.

   ```bash
   wamn org create "$ORG" --owner "$OWNER_EMAIL"
   ```

   For a new org, the command can take an hour, because it waits for the certificate before it invites the owner.
   The invitation Job must finish with `Complete`.
   On 2027-01-01, we checked the Google Cloud part of both commands against the existing org `dkk` and its environment `prod`, without a cluster.
   This check left out the keys and the backup bucket. The first run created only the A record `*.dkk.wamn.dev`, and the second run changed nothing.
   Then we deleted the A record `mgmt.dkk.wamn.dev`. The name servers return the address for `dkk`, `mgmt.dkk` and `prod.dkk`.
   We have not created a completely new org on GKE with this command yet (`wamn-der5n.44`).
6. Save an environment file such as `env.yaml`.
   Set `org` and `env` to the names you used to prepare the namespaces. The example uses `dkk` and `prod`.
   Run `wamn env create --env env.yaml`.
   `wamn env create` decodes the whole file, then uses `org`, `env`, and `prod`.
   Keep all other required fields in the file. The command accepts `projects: []`.
   `wamn env apply` needs at least one project. Each project needs its own `database` entry.
   To select an SSD for a project database disk, set `storage_class: premium-rwo` in its `database` entry.

   ```yaml
   org: dkk
   env: prod
   prod: true
   target: cloud
   revocation_seconds: 60
   projects: []
   ```

7. Make sure that the control Deployment in `<org>` shows its pod as ready.
   In `wamn-helm-<org>`, make sure that Helm lists `wamn-org` and `env-boundary-<env>` as deployed.
   Use a read-only query for this org and environment. Make sure that `registry.env.prod` matches `prod` in the environment file.
   In `<org>--<env>`, make sure that the namespace has `wamn.dev/org-name=<org>` and `wamn.dev/env=true`.
   If `prod` is `true`, make sure that `<org>--<env>` has the `wamn.dev/prod=true` label.
   Make sure that the ResourceQuota and LimitRange each have the name `wamn-env` in `<org>--<env>`.
   Make sure that both namespaces have the `default-deny` network policy.
   Send these requests through the Gateway. Make sure that curl accepts the certificate.
   Web returns HTTP 404 for `/api/session`. The management root redirects to the org console with HTTP 307.
   The `/` path returns HTTP 404 with an empty body until you upload the UI and the org chart selects its digest. [Platform UI files](deployment.md#platform-ui-files)

   ```bash
   curl -i "https://mgmt.$ORG.wamn.dev/"
   curl -i "https://$ORG.wamn.dev/api/session"
   curl -i "https://$ORG.wamn.dev/"
   ```

After you provision the environment, [add and apply projects](deployment.md#apply-projects-to-an-environment).

### Platform UI on GKE

On 2026-12-06, the running bundle had no UI. Service `c-dkk-http` had `"platformUi":null` in its `wamn.dev/web-release` annotation.
A build without `--cluster` pins no UI.

The build commands need the release checkout root, and `wamn platform deploy`, `wamn platform rollout`, `wamn org create`, and `wamn web upload` need no checkout.
The Docker configuration under `DOCKER_CONFIG` listed only the gcloud credential helper.
The platform values file sets `gcp.buckets.web` to `wamn-dev-web`.
For a first install, add `--system-database new` to the deploy command.

```bash
pnpm install --offline
cargo xtask build-platform --registry us-central1-docker.pkg.dev/wamn-dev/wamn --out '<bundle folder>' --cluster '<platform values file>'
wamn platform deploy '<platform values file>' --chart '<bundle folder>'
wamn platform rollout
```

The prepared org chart's `values.yaml` carries the UI digest in `control.platformUi`.
After rollout, make sure that the `wamn.dev/web-release` annotation on `c-dkk-http` shows that digest.

For the upload, `wamn` reads registry credentials only from `WAMN_REGISTRY_AUTH_FILE`. It needs an `auths` entry with a username and password and uses no credential helpers.
The agent used a Bash pipe to pass a short-lived token without saving it to a file. The upload reads the pipe once.
The bucket client uses Application Default Credentials. Set `GOOGLE_APPLICATION_CREDENTIALS` to the uploading account's credential file.
Without that variable, the client reads the default gcloud folder, which belongs to another account on the agent's machine.

```bash
GOOGLE_APPLICATION_CREDENTIALS="$CLOUDSDK_CONFIG/legacy_credentials/wamn-agent@wamn-dev.iam.gserviceaccount.com/adc.json" \
WAMN_REGISTRY=us-central1-docker.pkg.dev/wamn-dev/wamn \
WAMN_REGISTRY_AUTH_FILE=<(printf '{"auths":{"us-central1-docker.pkg.dev":{"username":"oauth2accesstoken","password":"%s"}}}' \
  "$(gcloud auth print-access-token --account=wamn-agent@wamn-dev.iam.gserviceaccount.com --project=wamn-dev)") \
wamn web upload --platform-ui '<digest>' --bucket gs://wamn-dev-web
```

The upload reported `platform-ui gs://wamn-dev-web/platform-ui/sha256-<hex>/ written`.

Through the Gateway, `/`, `/invite`, `/recover`, and `/reset` returned HTTP 200 with the same index page.
`/config.json` returned `{"org":"dkk"}`. Both asset files that the index names returned HTTP 200.
Control returned HTTP 404 `route-not-found` for `/api/session`.
The identity password listener returned HTTP 404 `not found` for `GET /password/session`. It accepts only POST.
Edge logs showed no bucket error.

A repeat of `wamn org create` keeps `control.platformUi`, so it needs no rollout. The fix resolves `wamn-der5n.24`.
On GKE, `wamn org create dkk --owner "$OWNER_EMAIL"` exited with status 0 from `/var/tmp/wamn-b2/outside`, a folder without a checkout.
The invitation Job completed, and the `wamn.dev/web-release` annotation on `c-dkk-http` kept the UI digest.
For an active owner who already enrolled, control reuses the user and owner records, sends no mail, and returns HTTP 204 without changing those records.

### Inspect the edge Gateway

The platform chart creates the Gateway, HTTPRoute, and HealthCheckPolicy. Each uses the name `wamn-edge` in `hosts`.
The Gateway uses class `gke-l7-global-external-managed`. It selects `wamn-edge` with address type `NamedAddress`.
Its `networking.gke.io/certmap` annotation selects the `wamn-edge` Certificate Manager map.
Its only listener uses HTTPS on port 443.
The HTTPRoute sends requests to Service `wamn-edge` on port 80.
The HealthCheckPolicy probes `/healthz` over HTTP on port 8081, the edge health port. [Health port](edge.md#health-port-connection-limit-and-pod-count)
The GCP values file sets `edge.replicas: 3`, one edge pod for each of the three `platform` nodes. [Node pools for node roles](#node-pools-for-node-roles)
An existing install keeps its own copy of the values in `platform-gcp.yaml`. Add `replicas: 3` under the `edge` key in that file.
Then run `wamn platform deploy platform-gcp.yaml --only platform`.

The NATS WebSocket route is untested on GCP.
Point the DNS record for `wamn-nats.<platform domain>` to the Gateway address.
Make sure that the certificate in the map covers this name.
The `wamn-nats` HTTPRoute in `platform` uses the same HTTPS listener on port 443.
It sends requests to the `wamn-nats` Service on port 8080. Its HealthCheckPolicy probes that port over TCP.

By default, the load balancer closes an idle WebSocket after 30 seconds.
It closes even an active WebSocket after 24 hours. See [Google Cloud timeouts](https://docs.cloud.google.com/load-balancing/docs/https/request-distribution#timeouts_and_retries).
The [edge](edge.md#connect-to-the-platform) sends a ping every 20 seconds and connects again after a disconnect.

The GKE Gateway controller creates the load balancer resources and the health-check firewall rule.
It generates prefixes and suffixes for resource names. Read the current names from these Gateway annotations.

- `networking.gke.io/forwarding-rules`
- `networking.gke.io/target-https-proxies`
- `networking.gke.io/url-maps`
- `networking.gke.io/backend-services`
- `networking.gke.io/health-checks`
- `networking.gke.io/firewalls`

The controller created these example resources after the third install of commit `45cecb18d` on cluster `wamn` on 2026-12-06.

- Forwarding rule `gkegw1-90tb-hosts-wamn-edge-wnhh9iixbw9o` serves `8.232.7.22` on port 443 only.
- The target HTTPS proxy and URL map both use `gkegw1-90tb-hosts-wamn-edge-k3qxvj3xjl1i`.
- The edge backend service and health check both use `gkegw1-90tb-hosts-wamn-edge-80-sq7nlb9m630y`.
- GKE uses `gkegw1-90tb-hosts-gw-serve404-80-fold5q4pdppk` and `gkegw1-90tb-hosts-gw-serve500-80-e6usnhduo0xb` for its default responses. Each name identifies a backend service and its health check.
- Network endpoint group `k8s1-3584efc0-hosts-wamn-edge-80-5043646c` is in `us-central1-a`.
- Health-check firewall rule `gkegw1-90tb-l7-wamn-global` allows TCP on all ports in network `wamn` from `130.211.0.0/22` and `35.191.0.0/16`.

```bash
kubectl --context=gke_wamn-dev_us-central1-a_wamn -n hosts get gateway wamn-edge -o wide
kubectl --context=gke_wamn-dev_us-central1-a_wamn -n hosts describe gateway wamn-edge
kubectl --context=gke_wamn-dev_us-central1-a_wamn -n hosts get httproute wamn-edge -o yaml
kubectl --context=gke_wamn-dev_us-central1-a_wamn -n hosts get healthcheckpolicy wamn-edge -o yaml
```

After the Gateway shows `PROGRAMMED`, wait for the first good answer through the public address.
On 2027-01-01, the Gateway showed `PROGRAMMED` after 127 seconds. TLS connections failed for 87 more seconds.
Make sure that the Gateway shows `PROGRAMMED` as `True` and that `ADDRESS` matches the reserved `wamn-edge` address.
Make sure that the route shows `Accepted` and `ResolvedRefs` as `True` in `status.parents[].conditions`.
Make sure that the HealthCheckPolicy targets the edge Service and uses the probe above.
Read the edge backend name from this Gateway's `networking.gke.io/backend-services` annotation. The health output identifies the network endpoint group.

```bash
BACKEND_SERVICE=$(kubectl --context=gke_wamn-dev_us-central1-a_wamn -n hosts get gateway wamn-edge \
  -o jsonpath='{.metadata.annotations.networking\.gke\.io/backend-services}' |
  grep -oE '[a-z0-9-]+-hosts-wamn-edge-80-[a-z0-9-]+')
gcloud compute backend-services get-health "$BACKEND_SERVICE" --global --project wamn-dev \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com
EDGE_ADDRESS=$(kubectl --context=gke_wamn-dev_us-central1-a_wamn -n hosts get gateway wamn-edge \
  -o jsonpath='{.status.addresses[0].value}')
gcloud compute forwarding-rules list --global --project wamn-dev \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com \
  --filter="IPAddress=$EDGE_ADDRESS" --format='table(name,portRange,ports)'
curl -sv https://control.wamn.dev/ -o /dev/null
```

Expect `healthState` to show `HEALTHY`. On 2026-12-06, the edge backend had one endpoint on port 8080.
Expect curl to verify the certificate for `control.wamn.dev`. The certificate covers `wamn.dev` and `*.wamn.dev`.
Before you upload the platform UI, expect `https://control.wamn.dev/` to return HTTP/2 404 with edge response headers.
Make sure that the forwarding rule from the Gateway annotation lists port 443 only. [Google Front End ports](https://docs.cloud.google.com/load-balancing/docs/https/request-distribution#open_ports)
On 2026-12-06, the port 80 TCP connection reached the Google front end. Curl exited with code 52 and printed `Empty reply from server`.

### CloudNativePG webhook on GKE

The first install on 2026-12-06 failed with `failed calling webhook "mcluster.cnpg.io": ... dial tcp <pod>:9443: i/o timeout`.
GKE sends control plane calls to webhooks through `konnectivity-agent` pods in `kube-system`. The webhook sees the pod as the source. The pod label is `k8s-app=konnectivity-agent`. [GKE troubleshooting](https://docs.cloud.google.com/kubernetes-engine/docs/troubleshooting/kubectl)

At the time, `allow-api-server-to-cnpg-webhook` admitted only API server addresses. In `platform`, `default-deny-ingress` blocked the CloudNativePG webhook call.
The infrastructure chart renders `allow-api-server-to-cnpg-webhook` only if `apiServer` is non-empty.
If `apiServer` is non-empty and the provider is `gcp`, the policy also admits `konnectivity-agent` pods on TCP port 9443.
The cert-manager and trust-manager webhooks run in `cert-manager`. That namespace has no default-deny ingress policy, so those webhooks need no exception.

## 5. Operations

### Restore node pools after the daily guard

The guard scales each pool to zero at 03:00 New York time.
With node roles, restore the [role pool sizes](#node-pools-for-node-roles) on the pools that serve each role.
During database disk work, [keep the host pool at zero until you remove the old disk](#move-the-project-database-to-ssd).
Without node roles, restore `default-pool` to three nodes.
Set `POOL` and `NODE_COUNT` for the pool to restore.

```bash
gcloud container clusters resize wamn --project=wamn-dev --zone=us-central1-a \
  --account=wamn-agent@wamn-dev.iam.gserviceaccount.com --node-pool="$POOL" --num-nodes="$NODE_COUNT"
```

After the pools resume, wait for `wamn-pg-1` and `wamn-nats` to be ready.
After pod replacement, reopen port-forwards.

The pods come back without action. On 2026-12-07, the resize took 104 s, and every pod was ready 96 s later.
They became ready in this order:

1. CloudNativePG, cert-manager, edge, and the SQL poolers, within 32 s of the nodes.
2. The collector and the three NATS members by 64 s. The NATS log shows a metadata leader at 49 s.
3. Identity, `wamn-pg-1`, and control `c-dkk` after 80 s. Identity opens its signing key through KMS before it logs `identity listening`.
4. The runtime operator after 96 s.

The runtime operator restarts until NATS answers. Its log shows `unable to create runtime operator: transport error: dial tcp ...:4222: i/o timeout`. It recovers by itself.

Each NATS member waits for its own node after a restore.
The GCP values require one member per node, so that one node failure leaves a quorum.
The base values only prefer separate nodes. On 2026-12-07, that preference let all three members start on the same node.
With the rule, a member stays Pending until a node without a member is ready. Its volume is zonal, so it can start on any node in the zone.
The platform deploy that added the rule replaced one member at a time. Two members moved to the free nodes, and the third stayed on its node.
From the first Pending sample to the first Ready sample, the three steps took 42 s, 51 s, and 27 s. Every 5 s sample showed a metadata leader.

### Move the project database to SSD

The project database uses a 100 GiB `premium-rwo` claim backed by a `pd-ssd` disk.
To move from the 50 GiB `standard-rwo` claim, use this procedure during a maintenance window.

1. Pause writes and record row counts for each table. Save the instance claim name, CNPG labels, `cnpg.io` annotations, and owner reference.
2. [Hibernate the CloudNativePG Cluster](#change-a-pools-machine-type). Wait for its database pods to stop. Resize the host pool to zero before you create the SSD claim.
3. Create a 100 GiB `premium-rwo` claim. Mount both claims in a pod on the database node. Run the pod as UID 26. Use `tar` to copy the top-level data directory. Compare the SHA-256 digest of every file. Compare the type, mode, and size of every entry.
4. Remove the copy pod. Set both persistent volumes to `Retain`, then delete both claims. Remove `claimRef` from the new volume. Recreate the instance claim with its original name, labels, annotations, and owner reference. Set `spec.volumeName` on the claim to bind it to the new volume.
5. Set the Cluster storage class to `premium-rwo` and its storage size to `100Gi`. Set `storage_class` and `storage` to the same values in the project's `database` entry in the environment file. Set `cnpg.io/hibernation=off`. Wait for the primary to be Ready.
6. Compare the row counts for every table with the counts from before the move. After the counts match, delete the old persistent volume and its disk. Restore the host pool to its [normal size](#node-pools-for-node-roles).

The move used this regional `SSD_TOTAL_GB` budget. The owner set a 490 GB limit during the copy.

| Step | Change in quota usage | Total usage |
| --- | ---: | ---: |
| Before the move | | 423 GB |
| Host pool at zero and database node replaced | −100 GB − 50 GB + 50 GB | 323 GB |
| New SSD attached during the copy | +100 GB | 423 GB |
| Old database disk removed | −50 GB | 373 GB |
| Host pool restored | +100 GB | 473 GB |

On 2026-12-11, all 24,505 file digests matched. One directory differed only in the setgid bit, which controls inherited group ownership.
The new volume group setting gave that directory mode `2700`. The old mode was `0700`.
Row counts matched for all 71 tables. The replication slot stayed reserved.

### Move existing JetStream stores to balanced disks

On a first install, copy the GCP values as usual. [GKE platform values](deployment.md#gke-platform-values)
For an existing cluster, use its active `platform-gcp.yaml`.
Set `nats.config.jetstream.fileStore.pvc.storageClassName` to `standard-rwo`.
Kubernetes cannot change the claim template on an existing StatefulSet.
Recreate the StatefulSet and replace one file store at a time. Each replacement disk starts empty.
One operator runs the move from one shell.

Use a maintenance window outside the daily guard. Finish any other rollout or node work before this move.
Pause stream writes, consumer activity, and changes to streams and accounts until the final comparison.
Message age limits still apply while traffic is paused. The project event stream removes messages after seven days.
Set `MOVE_END_UTC` to the UTC end time for the entire move. Allow time for recovery and the final comparison.
If the initial expiry test fails, resume normal traffic and choose a later window.

```bash
MOVE_END_EPOCH=$(date -u -d "${MOVE_END_UTC:?set the UTC end of the move}" +%s)
```

Keep at least two NATS members Ready throughout the move. Watch the members from a second terminal.
Count a member only when it reports Ready and has no termination timestamp.

```bash
kubectl --context=gke_wamn-dev_us-central1-a_wamn -n platform get pods --watch \
  -l app.kubernetes.io/instance=wamn,app.kubernetes.io/component=nats \
  -o custom-columns='NAME:.metadata.name,READY:.status.conditions[?(@.type=="Ready")].status,TERMINATING:.metadata.deletionTimestamp'
```

1. Make sure that [all members are Ready and current](#jetstream-replica-status).
   Run the [detailed stream check](#jetstream-lost-messages) for every stream.
   Run the status and replacement commands in the shell that set `MOVE_END_EPOCH`.
   Save the stream state as one baseline for the entire move.
   Record the original pod UIDs with the pod command in step 3.
2. Set `nats.statefulSet.merge.spec.updateStrategy.type` to `OnDelete` in `platform-gcp.yaml` for this move.
   This disables automatic rolling updates. [Kubernetes update strategies](https://kubernetes.io/docs/concepts/workloads/controllers/statefulset/#update-strategies)
   Make sure that the candidate release keeps the same NATS pod template, selector, member names, configuration, and disruption budget.
   Keep the same kubeconfig for both commands. `wamn` deploys to its current context.
   If that context differs from the GKE context below, stop before you delete the StatefulSet.
   Define `check_jetstream_usage` from the [store usage test](#jetstream-store-usage) in this shell.
   Save a recovery manifest with the old claim templates and the `OnDelete` strategy.
   Delete the StatefulSet with `--cascade=orphan` to keep its pods and claims.
   Deploy with the updated values and the [platform release configuration](deployment.md#gke-platform-values).

   ```bash
   (
     set -e -o pipefail
     TARGET_CONTEXT=gke_wamn-dev_us-central1-a_wamn
     if [[ $(kubectl config current-context) != "$TARGET_CONTEXT" ]]; then
       printf 'Stop: select the GKE context in the deployment kubeconfig\n' >&2
       exit 1
     fi
     k=(kubectl --context="$TARGET_CONTEXT" -n platform)
     RESTORE_STS=$(mktemp)
     "${k[@]}" get sts wamn-nats -o json | jq -e '
       del(.status) | .metadata |= {name, namespace, labels, annotations, ownerReferences}
       | .spec.updateStrategy = {type: "OnDelete"}' > "$RESTORE_STS"
     printf 'StatefulSet recovery manifest: %s\n' "$RESTORE_STS"
     check_jetstream_usage
     "${k[@]}" delete statefulset wamn-nats --cascade=orphan
     wamn platform deploy platform-gcp.yaml --only platform
   )
   ```

   If deployment fails or stops early, restore the controller if it is absent. Set `RESTORE_STS` to the printed path.
   Use the UID commands in step 3 to make sure that the controller owns all three original pods. Stop the disk move.

   ```bash
   kubectl --context=gke_wamn-dev_us-central1-a_wamn -n platform create -f "${RESTORE_STS:?set the recovery manifest path}"
   ```

3. Make sure that the new StatefulSet owns all three original pods. The pod owner UIDs must match the StatefulSet UID.
   Make sure that the file store template shows `standard-rwo` and the strategy shows `OnDelete`.

   ```bash
   kubectl --context=gke_wamn-dev_us-central1-a_wamn -n platform get sts wamn-nats \
     -o jsonpath='{.metadata.uid}{"\n"}{.spec.volumeClaimTemplates[?(@.metadata.name=="wamn-nats-js")].spec.storageClassName}{"\n"}{.spec.updateStrategy.type}{"\n"}'
   kubectl --context=gke_wamn-dev_us-central1-a_wamn -n platform get pods wamn-nats-0 wamn-nats-1 wamn-nats-2 \
     -o custom-columns='NAME:.metadata.name,UID:.metadata.uid,OWNER:.metadata.ownerReferences[0].uid'
   ```

4. Use the claim command in step 6. If a claim has a deletion timestamp, resume that member first.
   Otherwise, choose one pod whose file store still uses `standard`. Set `POD` to the chosen pod's name.
   Make sure that [all members are Ready and current](#jetstream-replica-status) and match the original stream state.
   Repeat the [detailed stream check](#jetstream-lost-messages).
   Repeat the expiry test with the same deadline before each replacement.

5. Record the old volume name and backing disk. Keep the old disks until the move passes the final comparison. [Disk identifiers](#3-teardown)
   Run the following commands to replace the selected member's disk.
   The commands require enough free `SSD_TOTAL_GB` quota for all remaining replacements.
   With three 20 GiB stores left, the move needs 60 GiB free. [Compute quotas](#compute-quotas)
   The [store usage test](#jetstream-store-usage) stops claim deletion above 80% or if a measurement fails.
   They set the old volume's reclaim policy to `Retain` so the disk stays available for recovery.
   Kubernetes protects the claim until the pod stops. The disruption budget applies to the eviction request. [Kubernetes eviction](https://kubernetes.io/docs/concepts/scheduling-eviction/api-eviction/)

   ```bash
   (
     set -e -o pipefail
     k=(kubectl --context=gke_wamn-dev_us-central1-a_wamn -n platform)
     CLAIM="wamn-nats-js-${POD:?set POD to the member to move}"
     REPLACEMENT_GIB=$("${k[@]}" get sts wamn-nats -o json | jq -er '
       select(.spec.updateStrategy.type == "OnDelete") | .spec.volumeClaimTemplates[]
       | select(.metadata.name == "wamn-nats-js" and .spec.storageClassName == "standard-rwo")
       | .spec.resources.requests.storage | capture("^(?<gib>[1-9][0-9]*)Gi$").gib')
     REMAINING=$("${k[@]}" get pvc wamn-nats-js-wamn-nats-{0,1,2} -o json | jq -er --arg claim "$CLAIM" '
       select((.items | length) == 3 and all(.items[]; .status.phase == "Bound"
         and (.metadata.deletionTimestamp == null or .metadata.name == $claim)
         and (.spec.storageClassName | IN("standard", "standard-rwo"))))
       | [.items[] | select(.spec.storageClassName == "standard")] | length | select(. > 0)')
     gcloud compute regions describe us-central1 --project=wamn-dev \
       --account=wamn-agent@wamn-dev.iam.gserviceaccount.com --format=json |
       jq -e --argjson required "$((REMAINING * REPLACEMENT_GIB))" '
         [.quotas[] | select(.metric == "SSD_TOTAL_GB")] as $quota
         | if ($quota | length) != 1 or ($quota[0].limit | type) != "number"
             or ($quota[0].usage | type) != "number" then error("missing SSD_TOTAL_GB quota")
           elif $quota[0].limit - $quota[0].usage < $required then error("insufficient SSD_TOTAL_GB quota")
           else {required_gib: $required, free_gib: ($quota[0].limit - $quota[0].usage)} end'
     check_jetstream_usage
     CLAIM_STATE=$("${k[@]}" get pvc "$CLAIM" -o json)
     PV=$(jq -er '
       select(.spec.storageClassName == "standard" and .status.phase == "Bound"
         and (.metadata.finalizers | index("kubernetes.io/pvc-protection")))
       | .spec.volumeName' <<< "$CLAIM_STATE")
     "${k[@]}" patch pv "$PV" --type=merge -p '{"spec":{"persistentVolumeReclaimPolicy":"Retain"}}'
     "${k[@]}" get pods wamn-nats-0 wamn-nats-1 wamn-nats-2 -o json | jq -e '
       (.items | length) == 3 and ([.items[].spec.nodeName] | unique | length) == 3
       and all(.items[];
         .metadata.deletionTimestamp == null and any(.status.conditions[];
           .type == "Ready" and .status == "True"))'
     "${k[@]}" get pdb wamn-nats -o json | jq -e '
       .status.currentHealthy == 3 and .status.desiredHealthy == 2 and .status.disruptionsAllowed == 1'
     POD_UID=$("${k[@]}" get pod "$POD" -o jsonpath='{.metadata.uid}')
     if (( $(date +%s) >= ${MOVE_END_EPOCH:?set the move deadline in Unix seconds} )); then
       printf 'Stop: the JetStream move deadline passed\n' >&2
       exit 1
     fi
     if jq -e '.metadata.deletionTimestamp == null' <<< "$CLAIM_STATE" >/dev/null; then
       "${k[@]}" delete pvc "$CLAIM" --wait=false
     fi
     jq -n --arg pod "$POD" --arg uid "$POD_UID" '{
       apiVersion: "policy/v1", kind: "Eviction",
       metadata: {name: $pod, namespace: "platform"},
       deleteOptions: {preconditions: {uid: $uid}}
     }' | "${k[@]}" create --raw "/api/v1/namespaces/platform/pods/$POD/eviction" -f -
   )
   ```

   If the eviction fails or fewer than two members are Ready, stop on this member. Leave the other claims alone.
   Keep the existing NATS server name for the replacement. Leave its JetStream peer registered so the other members can restore its data.
   If the eviction is refused, the original pod can keep using its claim while claim deletion is pending.
   After recovery, [make sure that all three members are Ready and current](#jetstream-replica-status).
   If the original pod still mounts the old claim, repeat steps 4 and 5 for that member.

6. Wait for the replacement claim to be Bound with `standard-rwo` and no deletion timestamp.
   Make sure that the replacement pod has a new UID and is Ready.
   Make sure that [all replicas are current](#jetstream-replica-status) and that stream state matches the original baseline.
   Repeat the [detailed stream check](#jetstream-lost-messages).
   If any claim, pod, or replica fails to recover, or stream state differs, stop before deleting another claim.
   Repeat steps 4 through 6 for each remaining file store.

   ```bash
   kubectl --context=gke_wamn-dev_us-central1-a_wamn -n platform get pvc wamn-nats-js-wamn-nats-{0,1,2} \
     -o custom-columns='NAME:.metadata.name,CLASS:.spec.storageClassName,PHASE:.status.phase,DELETING:.metadata.deletionTimestamp'
   kubectl --context=gke_wamn-dev_us-central1-a_wamn -n platform get pod "$POD" \
     -o custom-columns='NAME:.metadata.name,UID:.metadata.uid,READY:.status.conditions[?(@.type=="Ready")].status'
   ```

7. After the final comparison, make sure that every pod's `controller-revision-hash` matches the StatefulSet's `status.updateRevision`.
   Set `nats.statefulSet.merge.spec.updateStrategy.type` to `RollingUpdate` in `platform-gcp.yaml` for the next platform deploy. Keep the NATS pod template unchanged.
   Once all three members are Ready and current, resume normal traffic.

#### JetStream replica status

Make sure that each of the three pods is Ready on a separate node and that no pod is terminating.
Make sure that `platform/wamn-nats` has a PodDisruptionBudget with `maxUnavailable: 1` and a selector that matches those pods.
A disruption budget limits how many Ready pods a voluntary eviction can remove. A separate node failure can still reduce readiness below two.
Make sure that its status shows three healthy pods and one allowed disruption before you evict a member.

Read local JetStream status from each member during a quiet period. The negative limit requests every account.
If a request fails or reports fewer accounts than its total, stop. [NATS monitoring source](https://github.com/nats-io/nats-server/blob/v2.15.4/server/monitor.go#L3329-L3474)

For the disk move, run this with `MOVE_END_EPOCH` in the same shell.
It adds each stream's age limit to the timestamp of its oldest stored message.
If a message can expire by the deadline, or the stream permits per-message expiry, stop before replacing a disk.
The calculation drops fractional timestamp seconds so that the test treats expiry as slightly earlier. [NATS stream age limits](https://docs.nats.io/learn/jetstream/shaping-the-stream#the-limit)

```bash
(
  set -e -o pipefail
  for MEMBER in wamn-nats-0 wamn-nats-1 wamn-nats-2; do
    printf '%s\n' "$MEMBER"
    kubectl --context=gke_wamn-dev_us-central1-a_wamn -n platform exec "$MEMBER" -c nats -- \
      wget -q -T 5 -O- 'http://127.0.0.1:8222/jsz?accounts=true&streams=true&consumers=true&config=true&limit=-1' |
      jq -e --arg deadline "${MOVE_END_EPOCH:-}" '
        def safe_retention($end):
          all(.account_details[]?.stream_detail[]?;
            (.config.max_age | type) == "number" and .config.max_age >= 0
            and (.state.messages | type) == "number" and .state.messages >= 0
            and (.state.messages == 0 or (
              .config.allow_msg_ttl == false and (.config.subject_delete_marker_ttl // 0) == 0
              and (.config.max_age == 0 or
                ((.state.first_ts | sub("\\.[0-9]+Z$"; "Z") | fromdateiso8601)
                  + .config.max_age / 1000000000 > $end)))));
        if ((.account_details // []) | length) != .total then error("incomplete JetStream account list")
        elif $deadline != "" and (($deadline | tonumber) as $end |
            now >= $end or (safe_retention($end) | not))
          then error("deadline passed or message expiry can occur before the move ends")
        else {
          metadata: (.meta_cluster | {leader, cluster_size, replicas}),
          streams: [
            .account_details[]? | .id as $account | .stream_detail[]? |
            {account: $account, name, storage: .config.storage, replicas: .config.num_replicas,
             cluster: (.cluster | {leader, replicas}),
             state: (.state | {messages, bytes, first_seq, first_ts, last_seq, last_ts, num_deleted}),
             consumers: [
               .consumer_detail[]? | select(.config.durable_name != null and .config.durable_name != "") |
               {name, cluster: (.cluster | {leader, replicas})}
             ] | sort_by(.name)}
          ] | sort_by(.account, .name)
        } end'
  done
)
```

Make sure that all members agree on the metadata leader and show `cluster_size: 3`.
Make sure that they list the same streams and durable consumers.
A durable consumer keeps its delivery position across client restarts. [NATS consumer replication](https://docs.nats.io/learn/topologies/jetstream-in-a-cluster)
Make sure that each stream uses file storage, has three replicas, and has the same state on all three members.
For metadata, each stream, and each durable consumer, read the output from its own leader.
Require both other members as followers with `current: true` and `offline` absent or false.
If the leader is missing, any follower is behind, or a durable consumer lacks two followers, stop. [JetStream monitoring](https://docs.nats.io/learn/monitoring/jetstream-health)

#### JetStream lost messages

For each stream in the replica status, set `STREAM` to its name.
Set `NATS_CONTEXT` to the NATS CLI context for that account on GKE.
The context needs TLS trust and permission to request stream information and receive replies.
For WAMN-issued credentials, set `NATS_INBOX_PREFIX` to `_INBOX_wamn.<user-public-key>`. [Private NATS inboxes](https://examples.nats.io/examples/auth/private-inbox/cli)
The stream leader reports lost messages and follower status, including background catch-up. [NATS stream info API](https://github.com/nats-io/nats-server/blob/v2.15.4/server/jetstream_api.go#L2195-L2254)
If the command fails, stop the move.

```bash
(
  set -o pipefail
  nats --context="${NATS_CONTEXT:?set the account context}" ${NATS_INBOX_PREFIX:+--inbox-prefix="$NATS_INBOX_PREFIX"} request --raw \
    "\$JS.API.STREAM.INFO.${STREAM:?set the stream name}" '{"deleted_details":true}' |
    jq -e --arg stream "$STREAM" '
      .error == null and .config.name == $stream and (.state.messages | type) == "number"
      and .state.lost == null
      and ([.cluster.leader, .cluster.replicas[].name] | sort) == ["wamn-nats-0", "wamn-nats-1", "wamn-nats-2"]
      and all(.cluster.replicas[]; .current == true and (.offline == null or .offline == false))'
)
```

#### JetStream store usage

Define and run this function in the maintenance shell.
If any member exceeds 80% of its configured file store limit or a measurement fails, stop before any drain or disk change.

```bash
check_jetstream_usage() (
  set -e -o pipefail
  for MEMBER in wamn-nats-0 wamn-nats-1 wamn-nats-2; do
    kubectl --context=gke_wamn-dev_us-central1-a_wamn -n platform exec "$MEMBER" -c nats -- \
      wget -q -T 5 -O- http://127.0.0.1:8222/jsz |
      jq -e --arg member "$MEMBER" '
        if (.storage | type) != "number" or .storage < 0
            or (.config.max_storage | type) != "number" or .config.max_storage <= 0
          then error("missing JetStream store usage or limit on " + $member)
        elif .storage * 5 > .config.max_storage * 4
          then error("JetStream store exceeds 80% on " + $member)
        else {member: $member, used_bytes: .storage, limit_bytes: .config.max_storage} end'
  done
)
check_jetstream_usage
```

### Measure JetStream disk writes

Set `POD` to a NATS pod and find its node, machine type, mounted store device, and claim size.

```bash
NODE=$(kubectl --context=gke_wamn-dev_us-central1-a_wamn -n platform get pod "$POD" -o jsonpath='{.spec.nodeName}')
kubectl --context=gke_wamn-dev_us-central1-a_wamn get node "$NODE" -L node.kubernetes.io/instance-type
kubectl --context=gke_wamn-dev_us-central1-a_wamn -n platform exec "$POD" -c nats -- df -P /data
kubectl --context=gke_wamn-dev_us-central1-a_wamn -n platform get pvc "wamn-nats-js-$POD"
```

Take timestamped samples of the kubelet's cAdvisor counters at the start and end of each benchmark step.
cAdvisor reports resource usage for containers and nodes. Repeat for each NATS pod.

```bash
date -u +%FT%TZ
kubectl --context=gke_wamn-dev_us-central1-a_wamn get --raw "/api/v1/nodes/$NODE/proxy/metrics/cadvisor" |
  awk '/^container_fs_(writes_total|write_seconds_total|io_time_seconds_total|writes_bytes_total)\{/ &&
       index($0, "pod=\"" pod "\"") &&
       index($0, "namespace=\"platform\"") && index($0, "container=\"nats\"")' pod="$POD"
```

Select the `device` label that matches the file store mount. If the labels differ, match the mounted device by its Linux major and minor numbers.
If the pod has no series for that device, filter on `id="/"` instead of the pod, namespace, and container labels.
Those node counters show total activity on the device.
If either time counter is missing, use `/proc/diskstats` for that store at both boundaries of every step.
Match the major and minor device numbers from the `/data` mount. Repeat for each NATS pod.

```bash
(
  set -e
  k=(kubectl --context=gke_wamn-dev_us-central1-a_wamn -n platform)
  DEVICE=$("${k[@]}" exec "$POD" -c nats -- awk '$5 == "/data" {print $3; exit}' /proc/self/mountinfo)
  test -n "$DEVICE"
  date -u +%FT%TZ
  "${k[@]}" exec "$POD" -c nats -- awk -v device="$DEVICE" '
    $1 ":" $2 == device && NF >= 14 {
      printf "device=%s name=%s writes=%s sectors_written=%s write_ms=%s busy_ms=%s\n",
        device, $3, $8, $10, $11, $13
      found = 1
    }
    END { if (!found) exit 1 }
  ' /proc/diskstats
)
```

Subtract the start counters from the end counters. Divide milliseconds by 1,000 for seconds.
For write bytes, multiply the change in sectors written by 512. [Linux disk statistics](https://www.kernel.org/doc/html/latest/admin-guide/iostats.html)
If a pod, device, or its counters reset during a step, repeat the step to get two samples from the same series.
If either boundary sample is missing, repeat the step with the fallback.

| Counter | Calculation between samples |
| --- | --- |
| `container_fs_writes_total` | Divide the change by elapsed seconds for write operations per second (IOPS). |
| `container_fs_writes_bytes_total` | Divide the change by elapsed seconds and by 1,048,576 for MiB/s. |
| `container_fs_write_seconds_total` or `write_ms` | Report the change in seconds. Divide by completed writes for mean write time, if there were writes. |
| `container_fs_io_time_seconds_total` or `busy_ms` | Report the change in seconds. Divide by elapsed seconds for the share of time the device was busy. |

Use the lower of the disk-size limit and the machine-type limit for each rate.
For zonal `pd-balanced`, Google adds 6 IOPS and 0.28 MiB/s per GiB to a baseline of 3,000 IOPS and 140 MiB/s.
Use the total size of all attached `pd-balanced` disks because they share this budget.
For example, a 20 GiB JetStream store and a 50 GiB boot disk share up to 3,420 IOPS and 159.6 MiB/s.
The `e2-standard-4` node caps zonal `pd-balanced` writes at 15,000 IOPS and 240 MiB/s. [Persistent Disk limits](https://docs.cloud.google.com/compute/docs/disks/performance)

Log the rates, total write time, mean write time, and busy time for each disk and benchmark step.
If rates approach the shared limit and write times rise, compare the same workload with the `pd-ssd` limits for that disk size and node type.
An SSD upgrade gives more write capacity only if its effective limit is higher.
Include reads and activity from other disks on the node when you assess the shared limit. [cAdvisor counters](https://github.com/google/cadvisor/blob/master/docs/storage/prometheus.md)

### Pause

Scale the node pools to zero in GKE. The PostgreSQL volume keeps its data.

### Application operations

Control sends invitations through `user.invite`. If identity uses local mail, it writes the invitation to its local file.
[Deployment](deployment.md) describes separate application and invitation commands.

See [Recover a lost CDC slot](backup-and-recovery.md#recover-a-lost-cdc-slot).

#### Resend

On 2026-12-06, the agent streamed `latest` from Secret Manager into `platform/identity-resend` under `api-key`.

Define `prepare_resend_key` in the agent shell. [Key preparation function](#prepare-resend-key)
For a new cluster, prepare the `platform` namespace first. [Namespace command](deployment.md#prepare-the-platform-namespace)
Before you run the full platform deploy, run this command with the agent configuration.
If identity already uses Resend, the command reads the Secret name from the identity Deployment.
The command applies the same key rules to an existing `api-key` and a new key from Secret Manager.
This command keeps the key out of local files, logs, and shell history.

```bash
(
  set +x
  set -e -o pipefail
  resend_secret=$(kubectl -n platform get deployment identity --ignore-not-found \
    -o jsonpath='{.spec.template.spec.volumes[?(@.name=="resend")].secret.secretName}')
  if [ -z "$resend_secret" ]; then
    read -r -p 'Kubernetes Secret name for the first Resend setup: ' resend_secret
  fi
  test -n "$resend_secret"
  secret=$(kubectl -n platform get secret "$resend_secret" --ignore-not-found -o name)
  if [ -z "$secret" ]; then
    encoded_key=$(gcloud secrets versions access latest --secret=identity-resend \
      --account=wamn-agent@wamn-dev.iam.gserviceaccount.com --project=wamn-dev \
      --format='get[private](payload.data)' | tr '_-' '/+' | base64 -d | prepare_resend_key)
    printf '%s' "$encoded_key" | base64 -d | \
      kubectl -n platform create secret generic "$resend_secret" --from-file=api-key=/dev/stdin
  fi
  encoded_key=$(kubectl -n platform get secret "$resend_secret" -o jsonpath='{.data.api-key}')
  printf '%s' "$encoded_key" | base64 -d | prepare_resend_key > /dev/null
  printf 'Use %s for identity.resendSecret.\n' "$resend_secret"
)
```

If the command fails, stop. Before you deploy the platform, set the mail fields under the existing `identity` key in `platform-gcp.yaml`.
Keep the Secret name that the command prints. The example shows the recorded `resendSecret` value for the first install.
Keep `oauthEncryption` under `identity` so that identity uses Cloud KMS.
Set `resendFrom` to your verified Resend sender. The example shows the recorded sender, `noreply@wamn.dev`.

```yaml
  resendSecret: identity-resend
  resendFrom: noreply@wamn.dev
```

Identity uses `https://<org>.<platformDomain>` for invitation and password reset links.
After platform deploy, make sure that the `identity-settings` ConfigMap in `platform` shows `resend` as the mail mode.

### Rotate the Resend key

As the owner, create a new Resend key. Set `KEY_FILE` to the private file that contains the new key.
Define `prepare_resend_key` in the owner shell. [Key preparation function](#prepare-resend-key)
Define `upload_resend_version` in the owner shell. [Version upload step](#upload-resend-key-version)
Run `upload_resend_version`. Give the agent the version number it prints.

Define `prepare_resend_key` in the agent shell. [Key preparation function](#prepare-resend-key)
Use that version to update `data.api-key` in the Secret that the deployed `identity.resendSecret` names.

```bash
(
  set +x
  set -e -o pipefail
  resend_secret=$(kubectl -n platform get deployment identity \
    -o jsonpath='{.spec.template.spec.volumes[?(@.name=="resend")].secret.secretName}')
  test -n "$resend_secret"
  read -r -p 'New Resend key version number: ' resend_version
  [[ "$resend_version" =~ ^[1-9][0-9]*$ ]]
  encoded_key=$(gcloud secrets versions access "$resend_version" --secret=identity-resend \
    --account=wamn-agent@wamn-dev.iam.gserviceaccount.com --project=wamn-dev \
    --format='get[private](payload.data)' | tr '_-' '/+' | base64 -d | prepare_resend_key)
  printf '{"data":{"api-key":"%s"}}\n' "$encoded_key" | \
    kubectl -n platform patch secret "$resend_secret" --type=merge --patch-file=/dev/stdin
)
```

After the Secret update succeeds, restart the identity pods so that each pod reads the new key at startup.
Wait for the identity rollout to finish. Request password recovery for a known recipient.
Identity can return HTTP 202 even if mail delivery fails.
Keep the old key active until the recipient receives the recovery email.

### Deactivate a project deployment

`wamn env deactivate-project ORG/ENV/PROJECT` uninstalls application releases and keeps the project database and capture. It marks the registry deployment inactive and removes its project env memberships.
Pass `--data` to remove the database, roles, stream, publication, replication slot and reader.

### Inventory bench on GKE

`cargo xtask inventory-bench` sends inventory moves, adjustments, status changes and current reads to the app in timed bursts. The benchmark code, its configuration files and its README section are on the branch `inv-bench` at `b07787602`. They are not on `main`.
The bench changes inventory data. Run it only against an app whose data you can change.

The application client does not show the HTTP protocol or the HTTP/2 stream limit. Read both from the health request before the run.

```bash
curl -sv --trace-config http/2 -o /dev/null -I \
  https://dkk.wamn.dev/inventory/wamn-inventory/api/health 2>&1 \
  | grep -E 'ALPN: server|MAX_CONCURRENT_STREAMS'
```

Sign in with your own user just before the run, so that the session is new.

```bash
export WAMN_CONTROL_URL=https://mgmt.dkk.wamn.dev
wamn login --url "$WAMN_CONTROL_URL"
cargo xtask inventory-bench --app-url https://dkk.wamn.dev/inventory/wamn-inventory/api \
  --config packages/apps/wamn_inventory/bench/default.yaml --out /var/tmp/inventory-bench \
  --protocol h2 --stream-limit 100
```

During the run, record `kubectl top pods` for `platform`, `hosts`, `dkk` and `dkk--prod` every 10 s, with a UTC time.

#### Run 1 of 2026-12-08, database at 100m and 256Mi

The run used the default configuration and commit 462097c56. It ran from 2026-12-08T16:11:04Z to 16:21:38Z. The traces of this window are in `gs://wamn-dev-otel`.
The edge accepted HTTP/2, and it sent `MAX_CONCURRENT_STREAMS: 100`. The app held 501 rows, so the bench lowered the worker maximum from 512 to 501.

| Burst | Window (UTC) | Break | Rule | Workers held |
|---|---|---|---|---|
| 60 s | 16:11:06 to 16:12:07 | none | none | none, the burst ended at 32 workers |
| 180 s | 16:12:37 to 16:15:37 | step 6, 32 workers | throughput gain | 8 |
| 300 s | 16:16:07 to 16:21:07 | step 6, 32 workers | throughput gain | 8 |

In the 60 s burst, the 16-worker step broke the gain rule. The 32-worker step gained 14 percent, so the rule did not see two breaking steps in a row.

Steps of the 300 s burst, with latency in milliseconds. The other bursts gave similar values.

| Workers | Replies per second | p50 | p95 | p99 |
|---|---|---|---|---|
| 1 | 9.2 | 104 | 138 | 253 |
| 2 | 18.9 | 101 | 143 | 174 |
| 4 | 36.5 | 105 | 155 | 201 |
| 8 | 47.4 | 153 | 285 | 491 |
| 16 | 42.8 | 250 | 980 | 1493 |
| 32 | 42.8 | 534 | 1639 | 2244 |
| 8, held, 23 steps | 17.3 to 49.2 | 152 to 187 | 245 to 2081 | 299 to 2181 |

The highest rate was 49.2 replies per second at 8 workers, with p50 154 ms, p95 250 ms and p99 302 ms. From 8 workers on, the rate stayed at 40 to 49 replies per second, except during the database restart. Only the latency grew.
No step was client capped. The highest count of requests in flight was 32, under the stream limit of 100. So the second run with more clients did not run.

At one worker, the p50 latency of a single-line command was 105 ms for move, 106 ms for adjust, 110 ms for status change and 103 ms for a current read.

At the 32-worker steps, the app database pod `wamn-pg-8980fc3ca70ae258448ee563b29465f1-1` in `dkk--prod` used the most CPU: 678m and 730m against a request of 100m. The host group pod used 326m and 377m.
The memory of the same pod grew from 229Mi to 255Mi during the run. Its memory request and limit are 256Mi. At 16:20:03Z, Kubernetes ended its `postgres` container with `OOMKilled`, exit code 137. The probes failed with `unexpected EOF`, and a new container was Ready at 16:20:04Z.
From 16:19:57Z to 16:20:17Z, the bench recorded 5 `retry` refusals and 26 unknown results. No other pod restarted. After the run, the three nodes were Ready and the health request answered 204.

#### Traces of run 1

The hosts sample 10 percent of new traces. The objects of hour 16 hold 2219 inventory requests of run 1, which is 10.0 percent of the 22221 replies.
Load the hour as [Query one hour](observability.md#query-one-hour) shows, and keep the span `attributes` and the resource attributes as extra columns.
If DuckDB stops with an out-of-memory error, add `SET threads=1;` and use `maximum_object_size=67108864`. The hour holds 29 MB of JSON.

Every request reached the host `r-prod-f81fcd3160c4e467a7d1-http` in `dkk--prod`. The host's request span is its root `POST` or `GET` span. Its children nest as follows.

```text
POST or GET                       the host's request span
  invoke_component_handler        the component call
    wamn.operation.http           the operation
      wamn.auth.permissions       the permission check
        wamn.postgres.acquire     a connection of the platform class
        wamn.auth.perm.query      the permission query
      wamn.postgres.acquire       a connection of the guest-sql class
      wamn.postgres.bind_identity
      wamn.postgres               one span for each application SQL statement
```

Span names in the run window, with times in milliseconds:

| Span | Count | p50 | p95 |
|---|---|---|---|
| `wamn.postgres` | 6849 | 12.75 | 84.04 |
| `wamn.postgres.acquire` | 4439 | 1.24 | 7.97 |
| `wamn.auth.permissions` | 2219 | 2.88 | 9.98 |
| `invoke_component_handler` | 2219 | 82.30 | 434.84 |
| `wamn.operation.http` | 2219 | 70.78 | 418.64 |
| `wamn.auth.perm.query` | 2217 | 1.21 | 5.75 |
| `wamn.postgres.bind_identity` | 2217 | 1.63 | 7.12 |
| `POST` | 1545 | 93.87 | 534.26 |
| `GET` | 674 | 55.63 | 248.81 |

The request span by step set. A request belongs to the step in which its span starts. The step windows come from `report.json`.

| Steps | Requests | p50 | p95 |
|---|---|---|---|
| 1 worker | 28 | 21.2 | 63.2 |
| 32 workers | 123 | 487.4 | 1333.4 |

The mean time of each stage of a request, in milliseconds, for the requests with status 200. A step that follows a drop in workers is left out, because it still completes requests of the larger step.

| Workers | Requests | Request | Permissions | Guest connection wait | Bind identity | SQL statements | Component and operation, other |
|---|---|---|---|---|---|---|---|
| 1 | 28 | 28.0 | 1.5 | 0.8 | 1.2 | 13.9 | 11.8 |
| 2 | 51 | 32.3 | 2.0 | 1.0 | 1.1 | 16.9 | 12.4 |
| 4 | 116 | 38.3 | 2.2 | 1.1 | 1.5 | 22.9 | 11.9 |
| 8 | 1696 | 95.5 | 4.0 | 1.9 | 2.5 | 71.6 | 16.8 |
| 16 | 125 | 318.9 | 7.4 | 4.6 | 3.6 | 284.2 | 20.5 |
| 32 | 123 | 637.5 | 4.8 | 261.2 | 2.9 | 351.9 | 18.0 |

The handler span ends about 1 ms after the request span, so the stages add up to about 1 ms more than the request.
For a current read, the SQL span ends after the operation span. The last column therefore joins the time of the component outside the operation and the time of the operation outside its children.

The share of the request time, in the same step sets:

| Span | 1 worker | 32 workers |
|---|---|---|
| `wamn.operation.http` | 0.683 | 0.976 |
| `wamn.postgres` | 0.496 | 0.552 |
| `wamn.postgres.acquire` | 0.053 | 0.414 |
| `wamn.auth.permissions` | 0.052 | 0.008 |
| `wamn.postgres.bind_identity` | 0.041 | 0.005 |
| `wamn.auth.perm.query` | 0.025 | 0.003 |

A move, an adjustment and a status change each run 4 SQL statements. A current read runs 1. Each request also takes 2 connections, one of each class, and runs 1 identity bind and 1 permission query.
The two requests without a statement replied 503 at 16:20:02Z and 16:20:03Z, during the database restart. Each ended after 2 s in its wait for a platform connection.

The statements of a write, in order, with the p50 of a move in milliseconds:

| Position | Statement | 1 worker | 8 workers | 32 workers | 32 workers, p95 |
|---|---|---|---|---|---|
| 1 | the operation's `plan.sql` | 3.7 | 14.9 | 14.4 | 41.9 |
| 2 | the number sequence lookup | 1.5 | 4.5 | 3.8 | 20.0 |
| 3 | `platform.bump_counter` | 1.9 | 34.1 | 231.5 | 837.1 |
| 4 | the operation's `post.sql` | 4.5 | 13.2 | 18.7 | 32.8 |

At 32 workers, the p50 of statement 3 was 365.9 ms for an adjustment and 402.4 ms for a status change. The current read took 10.3 ms at 1 worker and 35.4 ms at 32 workers.
Statement 3 takes the next transaction number of the pattern `IT{seq:n,width=6}`. It updates one row of `platform.number_counter` for every write, and the row lock lasts until the commit. So the writes of all workers wait in turn for that row.

The wait for a connection, in milliseconds:

| Class | 1 worker p50 | 1 worker p95 | 32 workers p50 | 32 workers p95 |
|---|---|---|---|---|
| guest-sql | 0.55 | 1.90 | 245.5 | 395.0 |
| platform | 0.59 | 1.12 | 1.6 | 8.2 |

The host keeps at most 16 guest-sql connections for each project (`HOST_GUEST_POOL_MAX_SIZE` in `crates/postgres/src/pool.rs`). At 32 workers, the requests that hold a connection wait for the counter row, and the other requests wait for a connection.

The time outside the host is the bench p50 at 1 worker minus the p50 of the request span in the same steps:

| Burst | Bench p50 | Request span p50 | Outside the host |
|---|---|---|---|
| 1 | 105.6 | 23.8 | 81.8 |
| 2 | 105.6 | 21.0 | 84.6 |
| 3 | 104.2 | 20.6 | 83.7 |

These stages have no span:

- the bench client, the network and the Google load balancer
- the edge pod `hosts/wamn-edge`, which sends no spans
- the host's write-log claim, its result record and the transaction commit, which run outside `wamn.postgres`
- the component code between statements, which took a p50 of 0.15 ms to 0.18 ms for each gap
- the response body after the request span ends

The traces of run 2 are in hours 17 and 18. The section [Traces of run 2](#traces-of-run-2) gives them.

#### Database resize of 2026-12-08

Before the resize, the three nodes and the three NATS members were Ready, and health answered 204. Each node has 1930m CPU and 6170232Ki memory allocatable.
The database pod requested 100m and 256Mi on node `gsz4`. All three nodes are in `us-central1-a`.

| Node | Free CPU | Free memory |
|---|---|---|
| `3zc7` | 506m | 3281Mi |
| `b270` | 455m | 2884Mi |
| `gsz4`, with the database request freed | 301m | 3616Mi |

The target of 500m and 1Gi fit only on `3zc7`. The environment file came from `env.document`, and only `projects[inventory].database.cpu` and `.memory` changed.

`wamn env apply --env` ran from 17:36:47Z to 17:37:01Z, 13.5 s, and exited with status 1:

```text
Error: Configure project inventory failed. Run env apply again to continue.
    0: error returned from database: the database system is shutting down at line 346
```

The Cluster change started the database restart while the configure Job still ran SQL. The steps of the Job after that error did not run. Nobody ran the apply again.

| Time (UTC) | Event |
|---|---|
| 17:36:57 | The old database pod is Terminating. |
| 17:37:03 | The first read answers 503. |
| 17:39:59 | The old pod is Completed. |
| 17:40:04 | The new pod starts on `3zc7`. |
| 17:40:51 | The new pod is Ready. |
| 17:40:52 | A read answers 200 with 100 rows. |
| 17:41:01 | The change capture reader exits with `connection closed by server` and restarts. |

Health answered 204 in every request of a 1 s poll during the resize. Reads failed for at most 235 s, from 17:36:57Z to 17:40:52Z.
After the resize, the pod requested 500m and 1Gi with a memory limit of 1Gi. The Cluster reported `Cluster in healthy state`, and `env.document` returned 500m and 1Gi.

#### Run 2 of 2026-12-08, database at 500m and 1Gi

The run used `packages/apps/wamn_inventory/bench/long.yaml` and commit 9f93cc7c2. It ran from 2026-12-08T17:41:39Z to 18:02:42Z.
The edge accepted HTTP/2, and it sent `MAX_CONCURRENT_STREAMS: 100`.

| Burst | Window (UTC) | Break | Rule | Workers held |
|---|---|---|---|---|
| 60 s | 17:41:41 to 17:42:41 | none | none | none, the burst ended at 32 workers |
| 180 s | 17:43:11 to 17:46:11 | step 7, 64 workers | throughput gain | 16 |
| 300 s | 17:46:41 to 17:51:41 | step 7, 64 workers | throughput gain | 16 |
| 600 s | 17:52:11 to 18:02:12 | step 7, 64 workers | throughput gain | 16 |

In the 60 s burst, the 32-worker step gained 4.2 percent and broke the gain rule. The burst ended before a second step.

Steps of the 600 s burst, with latency in milliseconds. The other bursts gave similar values.

| Workers | Replies per second | p50 | p95 | p99 |
|---|---|---|---|---|
| 1 | 8.6 | 115 | 142 | 257 |
| 2 | 17.3 | 113 | 157 | 179 |
| 4 | 35.6 | 108 | 154 | 194 |
| 8 | 65.6 | 115 | 168 | 219 |
| 16 | 70.6 | 182 | 509 | 681 |
| 32 | 70.9 | 328 | 1036 | 1540 |
| 64 | 73.5 | 775 | 1434 | 1740 |
| 16, held, 52 steps | 63.7 to 78.6 | 163 to 207 | 413 to 597 | 566 to 996 |

The highest rate was 79.1 replies per second at 16 workers, in step 8 of the 180 s burst. That step had p50 183 ms, p95 722 ms and p99 1080 ms.
No step was client capped. The highest count of requests in flight was 64, under the stream limit of 100. So no run with more clients followed.
The run had no refusal, no unknown result, no transport error and no HTTP 401.

In the first burst at one worker, the p50 latency was 113 ms for move and 116 ms for status change. A current read took 99 ms. The 1-worker steps ran no adjustment.
The bench adjusts a row only when its starting quantity differs from the second target of 1000. Run 1 left many rows at 1000, so adjustments were 12 percent of run 2 replies against 30 percent in run 1.

At the 64-worker steps, the database pod used the most CPU: 1172m, 1169m and 1149m. The host group pod used 621m, 652m and 627m.
The database memory grew from 70Mi to 544Mi, under its limit of 1Gi. No pod restarted during the run. After the run, the three nodes were Ready and health answered 204.

| | Run 1 | Run 2 |
|---|---|---|
| Database CPU and memory | 100m, 256Mi | 500m, 1Gi |
| Bursts | 60, 180 and 300 s | 60, 180, 300 and 600 s |
| Break | step 6, 32 workers | step 7, 64 workers |
| Workers held | 8 | 16 |
| Highest replies per second | 49.2 at 8 workers | 79.1 at 16 workers |
| p50, p95 and p99 of that step | 154, 250 and 302 ms | 183, 722 and 1080 ms |
| 8-worker step of the longest burst | 47.4 per second, p50 153 ms | 65.6 per second, p50 115 ms |
| Writes in the replies | 70 percent | 62 percent |
| Highest requests in flight | 32 | 64 |
| Refusals and unknown results | 5 and 26, at the database OOM kill | 0 and 0 |
| Database CPU at the break | 678m and 730m | 1149m to 1172m |
| Database memory, highest | 255Mi, OOM kill | 544Mi |

#### Traces of run 2

The objects of hours 17 and 18 hold 7795 inventory requests of run 2, which is 10.0 percent of the 77582 replies. All requests replied 200.
The queries are the same as for run 1. The step windows come from the `report.json` of run 2.

Span names in the run window, with times in milliseconds:

| Span | Count | p50 | p95 |
|---|---|---|---|
| `wamn.postgres` | 22421 | 11.58 | 185.80 |
| `wamn.postgres.acquire` | 15612 | 1.46 | 8.39 |
| `wamn.auth.perm.query` | 7795 | 1.30 | 4.88 |
| `wamn.auth.permissions` | 7795 | 3.02 | 9.01 |
| `wamn.postgres.bind_identity` | 7795 | 1.63 | 5.54 |
| `wamn.operation.http` | 7795 | 88.31 | 515.38 |
| `invoke_component_handler` | 7795 | 99.81 | 529.49 |
| `POST` | 4875 | 152.28 | 609.18 |
| `GET` | 2920 | 44.26 | 167.83 |

The mean time of each stage of a request, in milliseconds, in the same form as for run 1:

| Workers | Requests | Request | Permissions | Guest connection wait | Bind identity | SQL statements | Component and operation, other |
|---|---|---|---|---|---|---|---|
| 1 | 38 | 28.4 | 2.0 | 1.1 | 1.2 | 15.8 | 9.4 |
| 2 | 85 | 34.5 | 2.2 | 1.0 | 1.2 | 18.2 | 12.8 |
| 4 | 147 | 34.0 | 2.3 | 1.2 | 1.4 | 18.8 | 11.6 |
| 8 | 245 | 47.3 | 2.8 | 1.6 | 1.7 | 28.9 | 13.9 |
| 16 | 6522 | 138.7 | 4.0 | 2.2 | 2.3 | 113.3 | 18.8 |
| 32 | 314 | 357.5 | 3.9 | 133.0 | 2.2 | 201.0 | 19.2 |
| 64 | 223 | 778.5 | 4.5 | 539.5 | 2.1 | 214.2 | 19.9 |

The request span p50 and p95 by worker count:

| Workers | 1 | 2 | 4 | 8 | 16 | 32 | 64 |
|---|---|---|---|---|---|---|---|
| p50 | 30.0 | 30.3 | 31.1 | 40.1 | 97.1 | 256.9 | 704.9 |
| p95 | 35.3 | 57.2 | 53.6 | 88.4 | 395.0 | 904.7 | 1410.8 |

The statements of a write, p50 in milliseconds. The 1-worker steps of run 2 ran no adjustment.

| Statement | Operation | 1 worker | 8 workers | 16 workers | 32 workers | 64 workers | 64 workers, p95 |
|---|---|---|---|---|---|---|---|
| `plan.sql` | move | 5.3 | 7.9 | 11.1 | 8.9 | 9.0 | 19.4 |
| number sequence lookup | move | 2.7 | 3.0 | 4.5 | 4.3 | 4.2 | 10.9 |
| `platform.bump_counter` | move | 3.0 | 6.3 | 90.9 | 145.1 | 202.5 | 813.6 |
| `post.sql` | move | 6.8 | 7.5 | 10.5 | 10.2 | 10.4 | 19.9 |
| `platform.bump_counter` | adjust | none | 7.5 | 95.6 | 257.9 | 178.5 | 965.5 |
| `platform.bump_counter` | status change | 3.0 | 5.6 | 91.2 | 142.9 | 143.2 | 888.1 |
| current query | current read | 10.4 | 16.1 | 24.5 | 23.1 | 21.7 | 53.5 |

The wait for a connection, p50 and p95 in milliseconds:

| Class | 1 worker | 16 workers | 32 workers | 64 workers |
|---|---|---|---|---|
| guest-sql | 0.99 and 1.54 | 1.53 and 5.72 | 120.98 and 221.52 | 527.06 and 725.82 |
| platform | 1.00 and 1.40 | 1.40 and 5.28 | 1.34 and 4.65 | 1.56 and 4.86 |

The time outside the host at 1 worker:

| Burst | Bench p50 | Request span p50 | Outside the host |
|---|---|---|---|
| 1 | 109.6 | 31.8 | 77.8 |
| 2 | 107.9 | 29.7 | 78.2 |
| 3 | 105.9 | 29.9 | 75.9 |
| 4 | 115.1 | 30.8 | 84.3 |

At 8 workers, a write's `post.sql` took 7.5 ms in run 2 against 13.2 ms in run 1. The counter row is then locked for a shorter time, and `platform.bump_counter` took 6.3 ms against 34.1 ms.
From 16 workers on, `platform.bump_counter` is again most of the request time. Above 16 workers, the SQL time stays near 200 ms, and only the wait for a guest-sql connection grows.

#### Run 3 of 2026-12-09, numbering without the row lock

Run 3 used platform 0.1.147 and inventory 0.3.0, with `long.yaml` and the same database size as run 2. A second run used 8 clients, because run 3 was client capped from 128 workers. The full report is [inventory-bench-report-2026-12-08-run3.md](inventory-bench-report-2026-12-08-run3.md).

| | Run 2 | Run 3 | Run 3, 8 clients |
|---|---|---|---|
| Workers held | 16 | 16, and 128 client capped | 16 and 64 |
| Highest replies per second at the 16-worker hold | 79.1 | 106.4 | 105.0 |
| p95 of that step, ms | 721.9 | 228.5 | 223.1 |
| Replies | 77582 | 104030 | 102097 |
| Refusals, unknown results, transport errors | 0, 0, 0 | 0, 0, 0 | 0, 0, 1 |

The number statement `platform.bump_counter`, host span p50 in milliseconds:

| Workers | 1 | 8 | 16 | 32 | 64 | 128 |
|---|---|---|---|---|---|---|
| Run 2 | 3.0 | 6.1 | 91.8 | 174.6 | 179.6 | none |
| Run 3 | 1.7 | 2.0 | 4.2 | 6.3 | 6.6 | 6.6 |
| Run 3, 8 clients | 1.7 | 2.1 | 4.3 | 7.5 | 6.8 | 6.6 |

The server time of `current.sql` and `move post.sql` per call, from 5 s snapshots of `pg_stat_statements` during the 8-client run, in milliseconds:

| Workers | 1 | 8 | 16 | 32 | 64 |
|---|---|---|---|---|---|
| `current.sql` planning | 8.2 | 17.6 | 57.8 | 99.8 | 103.7 |
| `current.sql` execution | 0.2 | 0.2 | 0.7 | 1.1 | 1.4 |
| `move post.sql` execution | 2.1 | 5.3 | 17.0 | 29.7 | 32.4 |

The mean time of each stage of a request in the 8-client run, in milliseconds:

| Stage | 1 worker, read | 1 worker, write | 16, read | 16, write | 64, read | 64, write |
|---|---|---|---|---|---|---|
| Bench p50 | 89.5 | 98.7 | 148.1 | 156.4 | 623.3 | 633.0 |
| Bench p50 minus edge p50 | 67.7 | 67.7 | 57.3 | 54.0 | 53.7 | 59.7 |
| Edge root span | 24.0 | 33.4 | 98.5 | 110.7 | 582.6 | 590.3 |
| Operation | 18.9 | 26.6 | 86.9 | 97.5 | 567.3 | 572.9 |
| Guest-sql connection wait | 0.2 | 0.3 | 0.4 | 0.4 | 414.7 | 410.6 |
| Guest statements | 11.2 | 13.8 | 68.2 | 61.3 | 121.7 | 103.2 |
| Identity checks after statements | 0.8 | 2.8 | 3.1 | 11.8 | 6.2 | 20.6 |
| Bind, claim, read position, commit, cache clear | 4.3 | 6.7 | 12.6 | 20.6 | 19.8 | 34.0 |

The database node, an `e2-standard-2`, ran at 100 percent CPU at the 16-worker hold. From 32 workers, 8 to 11 database sessions were on CPU in each 5 s sample. No session waited for a lock.
A read makes 7 round trips to the database and a write makes 16. Bead `wamn-kx5cb` holds the planning cost: the host runs `DEALLOCATE ALL` after each guest transaction, so no plan is reused.

#### Run 4 of 2026-12-09, prepared statements kept

Run 4 used platform 0.1.148 with `long.yaml` and `clients: 8`. The host keeps prepared statements on a guest connection between transactions. The full report is [inventory-bench-report-2026-12-09-run4.md](inventory-bench-report-2026-12-09-run4.md).

| Workers | Run 3 rate | Run 4 rate | Run 3 p50 | Run 4 p50 | Run 3 p95 | Run 4 p95 | Run 3 p99 | Run 4 p99 |
|---|---|---|---|---|---|---|---|---|
| 1 | 10.1 | 9.4 | 97.4 | 104.9 | 111.5 | 116.6 | 116.9 | 139.1 |
| 8 | 79.6 | 76.9 | 96.2 | 99.2 | 135.8 | 135.9 | 162.8 | 159.4 |
| 16 | 105.0 | 106.5 | 147.8 | 139.8 | 223.1 | 217.7 | 254.5 | 268.5 |
| 32 | 105.2 | 119.2 | 293.8 | 256.8 | 410.2 | 348.2 | 490.3 | 413.8 |
| 64 | 102.8 | 121.9 | 615.4 | 510.7 | 709.1 | 640.3 | 737.5 | 688.7 |
| 128 | 104.8 | 108.8 | 1182.4 | 1144.7 | 1383.0 | 1362.8 | 1431.7 | 1529.0 |

Rates are replies per second, and the other columns are milliseconds.

| | Run 3 | Run 4 |
|---|---|---|
| Database round trips per read | 7 | 5 |
| Database round trips per write | 16 | 11 |
| Statement calls without planning, 16 to 64 workers | almost none | 74 percent |
| `current.sql` planning at 64 workers, ms per call | 103.7 | 68.9 |
| Guest-sql connection wait at 64 workers, ms | 410 to 415 | 262 to 265 |
| Database CPU per reply at the 64-worker hold, ms | 14.3 | 12.1 |
| Refusals, unknown results, transport errors | 0, 0, 1 | 0, 0, 0 |

`current.sql` still plans on every call, because PostgreSQL chooses a custom plan for it each time.
The other statements mostly run a cached plan. Requests now wait first for one of the 16 guest-sql connections.

#### Run 5 of 2026-12-09, a statement for reads by id and the written join order

Run 5 used platform 0.1.149 and inventory 0.4.0 with `long.yaml` and `clients: 8`. Inventory 0.4.0 reads by id with `by_id.sql`, and its component keeps the written join order. The full report is [inventory-bench-report-2026-12-09-run5.md](inventory-bench-report-2026-12-09-run5.md).

| Workers | Run 4 rate | Run 5 rate | Run 4 p50 | Run 5 p50 | Run 4 p95 | Run 5 p95 | Run 4 p99 | Run 5 p99 |
|---|---|---|---|---|---|---|---|---|
| 1 | 9.4 | 9.3 | 104.9 | 106.2 | 116.6 | 123.3 | 139.1 | 235.1 |
| 8 | 76.9 | 86.6 | 99.2 | 89.6 | 135.9 | 118.0 | 159.4 | 164.9 |
| 16 | 106.5 | 139.1 | 139.8 | 108.1 | 217.7 | 170.7 | 268.5 | 228.7 |
| 32 | 119.2 | 172.7 | 256.8 | 182.2 | 348.2 | 276.8 | 413.8 | 323.1 |
| 64 | 121.9 | 176.6 | 510.7 | 348.5 | 640.3 | 498.9 | 688.7 | 575.3 |
| 128 | 108.8 | 165.1 | 1144.7 | 762.4 | 1362.8 | 942.0 | 1529.0 | 1047.7 |

Rates are replies per second, and the other columns are milliseconds.

| | Run 4 | Run 5 |
|---|---|---|
| Database round trips per read | 5 | 5 |
| Database round trips per write | 11 | 11 |
| Statement of a read by id | `current.sql` | `by_id.sql` |
| Plans against calls of that statement, whole run | plans on every call | 436 plans in 47 727 calls |
| Its planning at 64 workers, ms per call | 68.9 | 0.095 |
| Guest statements of a read at 64 workers, ms | 80.0 | 8.7 |
| Guest-sql connection wait at 64 workers, ms | 262 to 265 | 208 to 209 |
| Database CPU per reply at the 64-worker hold, ms | 12.1 | 8.3 |
| Refusals, unknown results, transport errors | 0, 0, 0 | 0, 0, 0 |

A read by id now plans only on the first calls of a connection. Requests still wait first for one of the 16 guest-sql connections.

#### Runs 6 and 7 of 2026-12-09, fewer database trips and a guest pool of 32

Runs 6 and 7 used platform 0.1.150 and inventory 0.5.0 with `long.yaml` and `clients: 8`. Run 6 kept the guest pool of 16. Before run 7, one `wamn env apply` set `guest_pool_size` to 32. The full report is [inventory-bench-report-2026-12-09-run6.md](inventory-bench-report-2026-12-09-run6.md).

| Workers | Rate 5 | Rate 6 | Rate 7 | p50 5 | p50 6 | p50 7 | p95 5 | p95 6 | p95 7 | p99 5 | p99 6 | p99 7 |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 1 | 9.3 | 10.3 | 10.6 | 106.2 | 95.2 | 92.2 | 123.3 | 117.6 | 115.3 | 235.1 | 134.8 | 167.8 |
| 8 | 86.6 | 95.1 | 100.0 | 89.6 | 82.1 | 77.8 | 118.0 | 108.4 | 101.3 | 164.9 | 126.9 | 119.8 |
| 16 | 139.1 | 145.2 | 149.9 | 108.1 | 103.8 | 97.2 | 170.7 | 161.0 | 170.9 | 228.7 | 191.6 | 221.1 |
| 32 | 172.7 | 158.1 | 165.2 | 182.2 | 202.6 | 177.0 | 276.8 | 768.7 | 344.7 | 323.1 | 925.9 | 457.9 |
| 64 | 176.6 | 157.9 | 195.5 | 348.5 | 391.7 | 324.2 | 498.9 | 563.8 | 486.3 | 575.3 | 646.0 | 539.7 |
| 128 | 165.1 | 154.6 | 196.9 | 762.4 | 786.0 | 638.3 | 942.0 | 1078.8 | 874.1 | 1047.7 | 1256.6 | 981.8 |

Rates are replies per second, and the other columns are milliseconds.

| | Run 5 | Run 6 | Run 7 |
|---|---|---|---|
| Guest pool | 16 | 16 | 32 |
| Database round trips per read | 5 | 3 | 3 |
| Database round trips per write | 11 | 4 | 4 |
| Guest-sql connection wait at 64 workers, ms | 208 | 50 | 72 |
| Guest sessions idle in transaction at the highest hold | 8.8 to 9.1 of 16 | 4.6 of 16 | 13.6 to 14.6 of 32 |
| Database sessions on CPU at the highest hold | 3.3 to 3.4 | 2.2 | 6.9 to 9.0 |
| Database CPU per reply at the highest hold, ms | 8.3 | 6.6 | 7.3 to 7.8 |
| Database node CPU at the highest hold | not sampled | 75 percent | 95 percent |
| Node of the host pod | not sampled | with the edge, 100 percent | without the edge, 92 to 94 percent |
| `anetd` and NATS CPU per reply at the highest hold, ms | not sampled | 3.0 and 4.2 | 4.0 and 4.0 |
| Refusals, unknown results, transport errors | 0, 0, 0 | 0, 0, 0 | 0, 77, 0 |

In run 6 the node of the host and the edge was the limit. In run 7 the database CPU is the limit.
The 77 unknown results of run 7 came while a draining host pod held 16 connections against the role limit of 32 (bead `wamn-7nlox.7`).

#### Run 8 of 2026-12-10, edge keeps connections and host handover

Run 8 used platform 0.1.151 with `long.yaml` and `clients: 8`. The edge keeps and renews its connections to the host, and a host goes unready before it refuses requests. The full report is [inventory-bench-report-2026-12-09-run8.md](inventory-bench-report-2026-12-09-run8.md).

| Workers | Rate 7 | Rate 8 | p50 7 | p50 8 | p95 7 | p95 8 | p99 7 | p99 8 |
|---|---|---|---|---|---|---|---|---|
| 1 | 10.6 | 10.4 | 92.2 | 94.8 | 115.3 | 108.5 | 167.8 | 137.7 |
| 8 | 100.0 | 85.3 | 77.8 | 85.0 | 101.3 | 135.7 | 119.8 | 204.5 |
| 16 | 149.9 | 122.6 | 97.2 | 125.2 | 170.9 | 200.7 | 221.1 | 277.7 |
| 32 | 165.2 | 104.7 | 177.0 | 297.1 | 344.7 | 458.7 | 457.9 | 540.2 |
| 64 | 195.5 | 93.2 | 324.2 | 646.5 | 486.3 | 1012.5 | 539.7 | 1173.2 |
| 128 | 196.9 | not reached | 638.3 | | 874.1 | | 981.8 | |

Rates are replies per second, and the other columns are milliseconds. Run 7 held 64 and 128 workers, and run 8 held 16.

CPU in milliseconds per reply at the holds:

| Run, held workers | Replies per second | Database | Host | Edge | CDC reader | NATS | `anetd` | All three nodes |
|---|---|---|---|---|---|---|---|---|
| 7, 64 | 176.7 | 7.79 | 5.04 | 1.30 | 0.62 | 3.97 | 4.05 | 27.99 |
| 7, 128 | 181.8 | 7.26 | 4.83 | 1.24 | 0.60 | 3.79 | 4.01 | 27.57 |
| 8, 16 | 107.7 | 8.19 | 5.07 | 0.60 | 0.72 | 4.04 | 1.90 | 27.45 |

Handover checks before run 8:

| Check | Target | Result |
|---|---|---|
| Host and edge images | 0.1.151 | 0.1.151 |
| Failed reads during the host restart | none | 113 of 186 polled reads failed, 02:41:32Z to 02:44:12Z, bead `wamn-5irew` |
| Connections refused by the database during the restart | none | 0 |
| Traced reads with `wamn.edge.connect` | absent on a reused connection | 0 of 12, then 5 of 21 |
| Edge forward mean of a read by id | | 9.7 and 10.5 ms, against 15.4 ms in the read cost measurement |

At 16 workers, 4.3 percent of traced requests open an edge connection, against all of them in run 7.
In run 8 the host pod ran on node `fpjm` with the database, and that node ran at 100 percent CPU. In run 7 the host ran on `k77b`. That placement set the limit of run 8 (bead `wamn-ox23w`).
