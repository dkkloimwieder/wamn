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

The owner also granted `wamnAgentIam`, `wamnAgentSaCreate`, and `wamnAgentTofuRead`.
The agent cannot read the permission lists for these custom roles or the project IAM policy.

Resource policies showed these results for the agent on 2026-12-06.

- The Cloud DNS zone `wamn-dev` grants `roles/dns.admin`.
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

The agent cannot list buckets, quota preferences, Pub/Sub topics, secrets, or custom roles. It cannot read the billing budget, guard function, or scheduler job. It cannot read IAM policies for service accounts, repositories, or the Cloud Run service.

## 1. Owner inputs

The owner supplies these external cloud inputs.

1. The agent identity. `CLOUDSDK_CONFIG` holds the login of `wamn-agent@wamn-dev.iam.gserviceaccount.com`.
   `wamn web upload` reads the credentials file that `GOOGLE_APPLICATION_CREDENTIALS` names.
   `KUBECONFIG` names the agent's dedicated file for cluster access.
2. The SSD quota. The quota preference `wamn-ssd-us-central1` sets `SSD_TOTAL_GB` in `us-central1` to 200.
   The platform chart sets `standard` for the NATS JetStream data volumes and the GCP collector queue.
   Other volumes use the cluster default, `standard-rwo` (`pd-balanced`). The `wamn-pg-1` volume uses that default.
   A teardown keeps the project quota preference.
   If the preference is missing, the owner sets it again.

   ```bash
   gcloud beta quotas preferences create --preference-id=wamn-ssd-us-central1 --project wamn-dev \
     --service compute.googleapis.com --quota-id SSD-TOTAL-GB-per-project-region \
     --dimensions region=us-central1 --preferred-value 200 --allow-high-percentage-quota-decrease
   ```

   The last flag allows a decrease of more than 10 percent in the effective quota.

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
   Grant Cloud KMS access to each service account that uses the key.
   The org chart creates `<org>/wamn-control-<org>`.
   The environment chart creates `<org>--<env>/wamn-host-<org>--<env>` for the shared host group.
   The environment and project Jobs use `<org>--<env>/wamn-env` and `<org>--<env>/<coordinate>-operation`, respectively.

   Use project number `540250462877` for `wamn-dev`.
   The `gcloud projects describe wamn-dev --project wamn-dev --format 'value(projectNumber)'` command needs the Cloud Resource Manager API.
   The API is disabled in `wamn-dev`. To use the lookup, enable the API first.
   Set the project number and the prefixes for the Workload Identity grants.

   ```bash
   NUMBER=540250462877
   POOL="principal://iam.googleapis.com/projects/$NUMBER/locations/global/workloadIdentityPools/wamn-dev.svc.id.goog/subject/ns"
   PRINCIPAL_SET="principalSet://iam.googleapis.com/projects/$NUMBER/locations/global/workloadIdentityPools/wamn-dev.svc.id.goog/namespace"
   ```

   Set the Cloud KMS project and region to the values in `identity.oauthEncryption`.
   Enable the Cloud KMS API in that project.
   If the `wamn` key ring or the `oauth-token` key is missing, create the missing resource.

   ```bash
   KMS_PROJECT=wamn-dev
   KMS_REGION=us-central1
   gcloud services enable cloudkms.googleapis.com --project "$KMS_PROJECT"
   gcloud kms keyrings create wamn --project "$KMS_PROJECT" --location "$KMS_REGION"
   gcloud kms keys create oauth-token --project "$KMS_PROJECT" --location "$KMS_REGION" \
     --keyring wamn --purpose encryption
   ```

   Grant identity access to encrypt and decrypt before you deploy the platform.
   Control saves and reads credentials and OAuth state. The host reads credentials and refreshes tokens. Identity saves and reads signing keys.

   ```bash
   gcloud kms keys add-iam-policy-binding oauth-token --project "$KMS_PROJECT" \
     --location "$KMS_REGION" --keyring wamn --member "$POOL/platform/sa/identity" \
     --role roles/cloudkms.cryptoKeyEncrypterDecrypter --condition=None
   ```

   Set the org and environment names in each shell that runs these grant commands.

   ```bash
   ORG='<org>'
   ENV='<env>'
   ENV_NAMESPACE="$ORG--$ENV"
   ```

   Under owner block D, the agent ran this command to grant Cloud KMS access to control.
   If you apply the grant as the owner, omit the agent account flag (`--account`).
   In the agent shell, set `NUMBER`, `POOL`, `KMS_PROJECT`, and `KMS_REGION` to the values above before you apply the grant.

   ```bash
   gcloud kms keys add-iam-policy-binding oauth-token --project "$KMS_PROJECT" \
     --account=wamn-agent@wamn-dev.iam.gserviceaccount.com \
     --location "$KMS_REGION" --keyring wamn --member "$POOL/$ORG/sa/wamn-control-$ORG" \
     --role roles/cloudkms.cryptoKeyEncrypterDecrypter --condition=None
   ```

   [Cloud KMS key creation](https://docs.cloud.google.com/kms/docs/create-key) and [key permissions](https://docs.cloud.google.com/kms/docs/iam) describe these commands.

   The owner grants registry read access to the entire org namespace and the entire environment namespace (D, 2026-11-21).
   If either grant fails, stop before deployment.

   ```bash
   gcloud artifacts repositories add-iam-policy-binding wamn --project wamn-dev --location us-central1 \
     --member "$PRINCIPAL_SET/$ORG" --role roles/artifactregistry.reader &&
   gcloud artifacts repositories add-iam-policy-binding wamn --project wamn-dev --location us-central1 \
     --member "$PRINCIPAL_SET/$ENV_NAMESPACE" --role roles/artifactregistry.reader
   ```

   On 2026-12-06, temporary pods in `dkk--prod` (`wamn-env`, `app.kubernetes.io/component=wamn-worker`) and `dkk` (`wamn-control-dkk`, `app.kubernetes.io/name=c-dkk`) used metadata server tokens to read `https://us-central1-docker.pkg.dev/v2/wamn-dev/wamn/wamn/packages/manifests/<digest>` and received HTTP 200.
   Both used `curlimages/curl` by digest at the `restricted` Pod Security level, and the `dkk` readiness probe always failed to keep Service traffic away.
   Repeat with the same pod configuration under existing RBAC and policies, then delete both pods as in the original test.

   Before the host first uses the key, grant it Cloud KMS access.

   ```bash
   gcloud kms keys add-iam-policy-binding oauth-token --project "$KMS_PROJECT" \
     --location "$KMS_REGION" --keyring wamn --member "$POOL/$ENV_NAMESPACE/sa/wamn-host-$ENV_NAMESPACE" \
     --role roles/cloudkms.cryptoKeyEncrypterDecrypter --condition=None
   ```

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
   Set `NUMBER` as in owner input 4. If you use the project number lookup, enable the Cloud Resource Manager API first.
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
- The `wamn` KMS key ring and its keys `oauth-token` and `etcd`. See owner input 4 for `oauth-token` use. The charts name no consumer for `etcd`.
- The cost guard `wamn-guard` acts once when a budget message crosses a threshold. At 50 percent it only logs, at 90 percent it sets every pool to 0 nodes, and at 100 percent it unlinks billing. It keeps the last threshold of the month in `gs://wamn-dev-tofu-state/guard/state.json`. The first message of a new month resets it.
- The Artifact Registry repository configured by the target holds platform images and product artifacts.
  The layout is `<registry>/wamn/{packages,components,releases}`.
  In `wamn-dev`, the registry is `us-central1-docker.pkg.dev/wamn-dev/wamn`.
  The `wamn` repository permits tag updates. The `wamn-kind` repository uses immutable tags.
  Its `delete-older-than-7-days` cleanup policy sets action `DELETE`, age older than 7 days, and tag state `ANY`.
  Cloud Functions created `gcf-artifacts` for the guard function image.
- The buckets `wamn-dev-web` and `wamn-dev-backups`.
- The VPC `wamn`, its subnet `wamn-us-central1` and the node service account `wamn-nodes`.
- The Cloud DNS zone `wamn-dev` and its records.
- The private Cloud DNS zones `wamn-kms` and `wamn-registry` on network `wamn`.
- The global address, Certificate Manager certificate and map `wamn-edge`, and DNS authorization `wamn-dev`.
- The registry grants for org and environment namespaces and the web bucket grants for the agent (owner inputs 4 and 9).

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

Set the quota caps. Google refuses a decrease of more than 10 percent without `--allow-high-percentage-quota-decrease`. Owner input 2 sets the SSD quota:

```bash
lower() {
  gcloud beta quotas preferences create --project=wamn-dev \
    --service=compute.googleapis.com --quota-id="$1" --preferred-value="$2" \
    --preference-id="$3" $4 --justification="wamn-dev test deployment cost cap" \
    --email=<owner email> --allow-high-percentage-quota-decrease
}
lower CPUS-ALL-REGIONS-per-project 8 wamn-cpus-all-regions ""
lower CPUS-per-project-region 8 wamn-cpus-us-central1 --dimensions=region=us-central1
lower STATIC-ADDRESSES-per-project 1 wamn-global-static-addresses ""
lower DISKS-TOTAL-GB-per-project-region 200 wamn-disks-us-central1 --dimensions=region=us-central1
gcloud beta quotas preferences list --project wamn-dev --format="value(quotaId,quotaConfig.grantedValue)"
```

To change a cap, run `gcloud beta quotas preferences update` with the same preference id.

Make the network and the node service account.
GKE uses `wamn-nodes` to [pull container images](https://docs.cloud.google.com/kubernetes-engine/docs/concepts/workload-identity), including Job images.
Enable the GKE metadata server on each node pool for Workload Identity.

For GCP envelope encryption, provision the key in [owner input 4](#1-owner-inputs).
Enable Private Google Access on the node subnet.
The host's Cloud KMS egress rule allows TCP port 443 only in the restricted Google API range `199.36.153.4/30`.
The host and environment worker registry egress rules allow the same range and port.
Control also permits public HTTPS. Pod network policies do not govern node image pulls.
The org installer sets `gcpEncryption` for Cloud KMS, and the platform value `registryEgress` sets the registry range.
[Org chart inputs](../../crates/platform-install/src/org.rs) and [platform chart values](../../deploy/charts/platform/README.md) describe these rules.
The policies allow control and the host to reach the GKE metadata server over HTTP.
When GKE supplies registry credentials through metadata, `networkPolicy.gcpMetadata` enables `allow-worker-to-gcp-metadata` in the `env-boundary` chart.
For pods labeled `app.kubernetes.io/component=wamn-worker`, this policy allows outbound traffic only to `169.254.169.252/32` on TCP port 988 and `169.254.169.254/32` on TCP port 80.
The `wamn-registry-helper` ConfigMap uses the same `credHelpers` entry for the registry host as the org chart.
The environment refresh Job mounts this ConfigMap on GKE and still mounts the `wamn-registry-pull` Secret on kind.
The policy and ConfigMap both exist in `dkk--prod`.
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

The `wamn` network uses two private DNS zones.
The zone `wamn-kms` serves `cloudkms.googleapis.com`.
The zone `wamn-registry` serves `pkg.dev` and `*.pkg.dev`.
The agent reconstructed these commands from the DNS answers below. The owner must make sure that they match the zones.

As the owner, inspect both zones and their records. Keep matching resources. Run only the commands for missing resources.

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

Create the registry. Grant read access to the node service account. Create the buckets.

```bash
gcloud artifacts repositories create wamn --project wamn-dev --location us-central1 \
  --repository-format=docker --description="wamn images and OCI artifacts"
gcloud artifacts repositories add-iam-policy-binding wamn --project wamn-dev --location us-central1 \
  --member serviceAccount:$NSA --role roles/artifactregistry.reader
gcloud storage buckets create gs://wamn-dev-web --project wamn-dev \
  --location us-central1 --uniform-bucket-level-access
gcloud storage buckets create gs://wamn-dev-backups --project wamn-dev \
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

The agent ran this test on 2026-12-06 in cluster `wamn`.
After you create the cluster, run the DNS and HTTPS tests before you deploy the platform.
Use the agent credentials above.
Set and export `KUBECONFIG` for cluster `wamn`.
Use one temporary pod for the DNS lookups and HTTPS requests.
Stop if a command fails.

```bash
kubectl -n default run restricted-api-test --image=curlimages/curl --restart=Never --rm -i \
  --command -- sh -ec '
    kms=$(nslookup cloudkms.googleapis.com.)
    registry=$(nslookup us-central1-docker.pkg.dev.)
    printf "%s\n" "$kms" "$registry"
    printf "%s\n" "$registry" | grep -Eq "^us-central1-docker[.]pkg[.]dev[.]?[[:space:]]+canonical name = pkg[.]dev[.]?[[:space:]]*$"
    expected=$(printf "199.36.153.%s\n" 4 5 6 7)
    for answer in "$kms" "$registry"
    do
      addresses=$(printf "%s\n" "$answer" | awk "/^Name:/ {found=1} found && /^Address:/ {print \$2}" | sort -u)
      test "$addresses" = "$expected"
    done
    format="HTTP %{http_code} ssl_verify %{ssl_verify_result} remote %{remote_ip}"
    kms_http=$(curl -sS --max-time 15 -o /dev/null -w "$format" https://cloudkms.googleapis.com/)
    registry_http=$(curl -sS --max-time 15 -o /dev/null -w "$format" https://us-central1-docker.pkg.dev/v2/)
    printf "%s\n" "$kms_http" "$registry_http"
    printf "%s\n" "$kms_http" | grep -Eq "^HTTP 404 ssl_verify 0 remote 199[.]36[.]153[.][4-7]$"
    printf "%s\n" "$registry_http" | grep -Eq "^HTTP 401 ssl_verify 0 remote 199[.]36[.]153[.][4-7]$"
  '
```

The pod ran on a node with a public address.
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
For an existing cluster, the owner runs three updates, one per flag.

```bash
gcloud container clusters update wamn --project wamn-dev --zone=us-central1-a --logging=SYSTEM
gcloud container clusters update wamn --project wamn-dev --zone=us-central1-a --monitoring=SYSTEM
gcloud container clusters update wamn --project wamn-dev --zone=us-central1-a --disable-managed-prometheus
```

After GKE creates the cluster, the owner grants access to identity, the collector, and the edge before platform deployment. [Owner inputs 4, 5, and 8](#1-owner-inputs)

On 2026-12-06, cluster creation took 438 seconds. [GKE version and cluster measurements](deployment.md#google-cloud-platform)

### Owner cleanup

These cleanup items are pending. The agent left the resources in place.

- Firewall rule `wamn-edge-health-check`.
- VM `wamn-bench-client` (`TERMINATED`) and its 30 GB `pd-standard` disk.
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
Delete the Gateway while the cluster still runs. Then delete the HTTPRoute and Service.
GKE keeps the network endpoint group while the Service exists. [Prevent leaked network endpoint groups](https://docs.cloud.google.com/kubernetes-engine/docs/how-to/standalone-neg#preventing_leaked_negs)

```bash
kubectl --context=gke_wamn-dev_us-central1-a_wamn -n hosts delete gateway wamn-edge
kubectl --context=gke_wamn-dev_us-central1-a_wamn -n hosts delete httproute wamn-edge
kubectl --context=gke_wamn-dev_us-central1-a_wamn -n hosts delete service wamn-edge
```

Wait until the forwarding rule and edge network endpoint group for `wamn-edge` disappear from the lists below.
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

The disks for `wamn-pg-1`, the data and resolver volumes of each `wamn-nats` member, and `otel-collector-queue` stay after the delete.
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

Use the target's configured registry for artifact production and publication.
Loopback registries use HTTP.
[Building](building.md#platform-artifacts) describes artifact production.

[Deployment](deployment.md#local-platform) describes prepared chart deployment, status, access, and cleanup on kind.
The 2026-12-06 run reached control through the public Gateway. The collector wrote a trace object.
Production policies outside this run still need cloud testing.
Use the prepared chart bundle and the cloud credentials described above.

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

The owner runs step 1. The agent runs steps 2 through 7.

1. Grant registry read access to `<org>` and `<org>--<env>`. [Owner input 4](#1-owner-inputs)
2. Set `ORG` to the org name. Grant Cloud KMS access to `<org>/wamn-control-<org>`. [Owner input 4](#1-owner-inputs)
   Set `EDGE_ADDRESS` to the reserved `wamn-edge` address. [Edge setup commands](#set-up-the-edge-address-and-certificate)
   Read the A record for `<org>.wamn.dev` with the agent configuration.
   If the address matches, keep the record. If the record is missing, create it.
   If the address differs, report the mismatch and stop.

   ```bash
   (
     set -e
     DNS_NAME="$ORG.wamn.dev."
     current_address=$(gcloud dns record-sets list --project wamn-dev --zone=wamn-dev \
       --account=wamn-agent@wamn-dev.iam.gserviceaccount.com \
       --name="$DNS_NAME" --type=A --format='value(rrdatas)')
     if [ -z "$current_address" ]; then
       gcloud dns record-sets create "$DNS_NAME" --project wamn-dev --zone=wamn-dev \
         --account=wamn-agent@wamn-dev.iam.gserviceaccount.com \
         --type=A --ttl=300 --rrdatas="$EDGE_ADDRESS"
     elif [ "$current_address" != "$EDGE_ADDRESS" ]; then
       printf '%s points to %s. Expected %s.\n' "$DNS_NAME" "$current_address" "$EDGE_ADDRESS" >&2
       exit 1
     fi
   )
   ```

3. Follow the platform deployment procedure before you create the first org. [Google Cloud platform values](deployment.md#gke-platform-values)
   Keep the exported `HELM_REGISTRY_CONFIG` for org and environment creation.
4. Set `ENV` to the environment name. Create both namespaces and give Helm ownership.
   If a namespace already exists, require both matching Helm release annotations and `app.kubernetes.io/managed-by=Helm`.
   If a command fails, stop.
   Omit the `wamn-registry-pull` Secret and the local OAuth key. GCP uses Cloud KMS for OAuth encryption.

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

   The invitation Job must finish with `Complete`.
6. Save an environment file such as `env.yaml`.
   Set `org` and `env` to the names you used to prepare the namespaces. The example uses `dkk` and `prod`.
   Run `wamn env create --env env.yaml`.
   `wamn env create` decodes the whole file, then uses `org`, `env`, and `prod`.
   Keep all other required fields in the file. The command accepts `projects: []`.
   `wamn env apply` needs at least one project. Each project needs its own `database` entry.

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
   Control answers `/api/session` with a JSON `route-not-found` error.
   The `/` path returns HTTP 404 with an empty body until you upload the UI and the org chart selects its digest. [Platform UI files](deployment.md#platform-ui-files)

   ```bash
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
The HealthCheckPolicy probes `/healthz` over HTTP on port 8080.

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
Restore the approved node pool sizes in GKE. `default-pool` has 3 nodes.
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

On 2026-12-08, the agent ran `gcloud container clusters resize wamn --node-pool default-pool --num-nodes 3 --zone us-central1-a`.
The command took 73.5 s. When it ended, the three nodes were Ready.
The number of pods that were not Ready went from 45 to 1 in 114 s.
The inventory database showed `Waiting for the instances to become active` for 33 s and then became healthy.
The remaining pod was `wamn-nats-0`. It stayed Pending, and the scheduler event was:

```text
0/3 nodes are available: 1 Insufficient cpu, 2 node(s) didn't match pod anti-affinity rules.
```

Node `3zc7` had 1824m of its 1930m CPU requested, and the member needs 210m.
Each of the other two nodes already held a member, and the GCP rule allows one member per node.
Before the member started, other pods filled `3zc7`. Bead `wamn-jmxbl` tracks this.
While a member is down, every environment apply fails. The section below shows the error.

### Inventory client on GKE, 2026-12-08

The agent served the inventory client 0.2.0 in `dkk/prod`, project `inventory`, app `wamn-inventory`.
The run used several owner blocks, because it stopped at each failure.
The evidence is in `/var/tmp/wamn-b2/gke-client/` on the agent's machine.

#### Database volume growth

Before the change, the region quota `SSD_TOTAL_GB` had a limit of 200 GB and a use of 163 GB.
The inventory database volume was 1Gi, and 599M of 974M was in use (63%).
The agent read the environment document from `env.document` with `curl` and the session's bearer header. The CLI has no command for this route.
The agent changed only `projects[inventory].database.storage` from `1Gi` to `10Gi` and ran `wamn env apply`.

| Time from the apply | Event |
|---|---|
| 20.5 s | `wamn env apply` ended with `{"configured":true}` |
| 14 s | The claim showed `Resizing` |
| 20 s | The claim showed `FileSystemResizePending` |
| 77 s | The claim capacity was `10Gi` |

The resize was online. The events showed `ExternalExpanding`, `Resizing`, `FileSystemResizeRequired`, and `FileSystemResizeSuccessful`.
The PostgreSQL pod did not restart, and the Cluster was healthy in every 5 s sample.
After the resize, the file system was 9.9G with 599M in use (6%). The GCE disk was 10 GB.

#### Package, client, and deploy

| Step | Duration | Result |
|---|---|---|
| `wamn build apps/wamn_inventory` | 21.9 s | package `wamn_inventory` 0.2.0 |
| `wamn publish` | 12.4 s | `sha256:b7b41140f460c089910d9764029821fb459c3ee6b0c5f825c94f3e9639a60747` |
| `cargo xtask platform-ui-openapi` | 18.0 s | `app.openapi.json` and `control.openapi.json` |
| `wamn web build --package apps/wamn_inventory` | 2.3 s | web version 0.1.0 |
| `wamn web push` | 2.5 s | `sha256:a600d723943fa3ac115e11ca282887f7070f81a21b845716f16e2e237ec391ca` |
| `wamn deploy --release` | 24.4 s | the Job succeeded |
| `wamn web upload --web` | 2.9 s | `clients/wamn_inventory/<hex>/` |

The first web build stopped with `Missing build output file` for `apps/target/wamn/platform_ui/app.openapi.json`.
`cargo xtask platform-ui-openapi` writes that file. [Web upload](web-upload.md#build-and-push) now names the step.
The deploy takes the published package digest as the release digest. The deploy output showed the same digest.
After the deploy, `inventory.current` returned 100 rows.
`inventory.history` with `newest_first` returned one row for `INV000001`, because each example row has one record.
With `newest_first` and `after_cursor` together, the route refused with `invalid_input` on field `newest_first`.

#### Client pin

The pin takes the package name `wamn_inventory`, not the client name `wamn-inventory`.
With `wamn-inventory`, `wamn env apply` refused the file and sent no request: `expected a snake_case package name`.
The upload path also uses the package name: `clients/wamn_inventory/<web digest hex>/`.

The first apply with the correct name failed after 8.6 s. The CLI showed `identity NATS request failed: 503 Service Unavailable`.
The identity log showed `NATS account update received 2 of 3 member acknowledgments`, because `wamn-nats-0` was Pending.
To make room, the agent deleted one `kube-dns` pod on `3zc7`. Its Deployment had a second Ready replica.
The replacement started on `gsz4` and was Ready after 7.6 s. `wamn-nats-0` started on `3zc7` and was Ready after 39.1 s.

The next apply succeeded in 17.7 s, and `env.document` showed the pin.
The app Service annotation `wamn.dev/web-release` still had `"client":null`, and the mount answered 404 for 2 minutes.
Only the deploy operation writes the app chart values. Bead `wamn-vux3x` tracks this.
A second `wamn deploy --release` with the same digest took 16.4 s. After it, the annotation held the pin, and the mount answered 200.

#### Platform upgrade for the client

The client reads `org_host` from its `config.json`. Edge-web 0.1.145 wrote no `org_host`, so the platform needed an upgrade.
The first `cargo xtask build-platform` at platform version 0.1.145 ran 1392 s and then stopped:

```text
web artifact us-central1-docker.pkg.dev/wamn-dev/wamn/wamn/platform-ui:0.1.145 holds sha256:6408c28f..., but the web build packs to sha256:64a013ea.... Tags are immutable and nothing was pushed
```

Before it stopped, the build pushed four images and moved their 0.1.145 tags. Bead `wamn-8aaue` tracks this.
Commit `b68b194b3` set version 0.1.146 in five charts: app, env-boundary, env, platform, and project.

| Step | Duration | Result |
|---|---|---|
| `cargo xtask build-platform` at `b68b194b3` | 95.7 s | chart `sha256:74b9c0ee52c6161f608e18a6c9fae2c82a584c3b368acfd0500ccbdb4d0443b2` |
| `wamn platform deploy` | 58.1 s | |
| `wamn platform rollout` | 72.0 s | |
| `wamn web upload --platform-ui` | 2.7 s | UI `sha256:667801366bc081d00b0f1f4a30d32959c01cd9e16b74cebde480e809ca7f0f57` |

The build used `/var/tmp/wamn-b2/install/platform-gcp.yaml` without a change. The agent did not run the Resend setup.
The upgrade changed the images of control `c-dkk`, the host group, the CDC reader, `wamn-edge`, and identity.
Those pods were replaced. The NATS members and both PostgreSQL pods did not restart.
No pod stayed Pending, and the three NATS members stayed Ready.
For about one minute after the rollout, the app health check answered 502. In that time, the host group pod was replaced.
After the rollout ended, the old host pod stayed `Terminating` for 5 minutes.
After the upgrade, the free CPU was 256m on `3zc7`, 455m on `b270`, and 201m on `gsz4`.

The final checks passed. `config.json` held `org`, `org_host` (`dkk.wamn.dev`), and `project`.
The index page and its script and style files answered 200. Without a session, `api/inventory/current` answered 401.
A browser test of the page and of the sign-in return is still needed.

### Pause

Scale the node pools to zero in GKE. The PostgreSQL volume keeps its data.

### Application operations

Control sends invitations through `user.invite`. If identity uses local mail, it writes the invitation to its local file.
[Deployment](deployment.md) describes separate application and invitation commands.

See [Recover a lost CDC slot](backup-and-recovery.md#recover-a-lost-cdc-slot).

#### Resend

On 2026-12-06, the agent streamed `latest` from Secret Manager into `platform/identity-resend` under `api-key`.

Define `prepare_resend_key` in the agent shell. [Key preparation function](#prepare-resend-key)
After infrastructure creates the `platform` namespace, run this command with the agent configuration.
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
Set `inviteUrl` to the HTTPS origin of your intended first org. The example shows the recorded value for `dkk`.

```yaml
  resendSecret: identity-resend
  resendFrom: noreply@wamn.dev
  inviteUrl: https://dkk.wamn.dev
```

Identity uses `inviteUrl` as the base address for invitations and password resets across all orgs (`wamn-der5n.22`).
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

`wamn env deactivate-project ORG/ENV/PROJECT` uninstalls releases and removes credentials, streams, and replication slots. It marks the registry deployment inactive and removes its project env memberships.
Pass `--data` to also remove the retained database and its roles.
