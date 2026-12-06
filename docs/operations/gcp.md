# Google Cloud

This page describes cloud prerequisites and operations for project `wamn-dev`.
See [the deployment boundary](#4-platform-deployment-boundary) before deployment.

Set these variables before each command on this page.

```bash
export CLOUDSDK_CONFIG=$HOME/.config/gcloud-wamn-agent
export KUBECONFIG=$HOME/.kube/wamn-dev
```

## Cloud credentials and prerequisites

The operator maintains the gcloud login in `CLOUDSDK_CONFIG`.
Keep these variables set for `gcloud` and `kubectl` reads and writes.
Keep the operator's default gcloud and Kubernetes files separate from the agent files above.

Use the project, zone, and cluster name in the GCP values file when you get cluster credentials. [GCP values](../../deploy/charts/platform/values-gcp.yaml)
Install `gke-gcloud-auth-plugin` on the deployment host so kubectl can use the gcloud login.

## Who runs these commands

The agent uses the account in [owner input 1](#1-owner-inputs) and follows the [cloud credential setup](#cloud-credentials-and-prerequisites).
The agent can run read-only `gcloud` and `kubectl` commands with its own scoped permissions.
Every GCP change requires an owner block that names it.

The owner handles billing, API setup, quotas, IAM grants, secrets, and teardown approval. See [1. Owner inputs](#1-owner-inputs).

The owner reads project-level roles. The agent cannot read the project IAM policy. The Cloud Resource Manager API is disabled in `wamn-dev`.

Resource policies showed these results for the agent on 2026-12-06.

- The Cloud DNS zone `wamn-dev` grants `roles/dns.admin`.
- The `wamn-dev-web` bucket grants both roles listed in owner input 10.
- The `wamn-dev-otel` bucket grants `roles/storage.objectViewer`.
- The `wamn-dev-tofu-state` bucket grants `roles/storage.objectAdmin`, `roles/storage.objectViewer`, and `roles/storage.legacyBucketReader`.
- The `wamn-dev-backups` bucket, the `wamn` KMS key ring, and its `etcd` and `oauth-token` keys show no direct grants.

The agent cannot confirm the grant in owner input 3 because it cannot read the secret's IAM policy.

The agent can read compute quotas, instances, disks, networks, subnets, firewall rules, and addresses. It can read forwarding rules, proxies, URL maps, backend services, health checks, and network endpoint groups.
It can read GKE clusters and server configuration, Artifact Registry repositories, KMS key rings, keys and key IAM policies, service accounts, and Certificate Manager resources.
It can list enabled services and read `wamn-dev` DNS records and the [guard state object](#2-project-resources).

The agent cannot list buckets, quota preferences, Pub/Sub topics, secrets, or custom roles. It cannot read the billing budget, guard function, or scheduler job. It cannot read IAM policies for service accounts, repositories, or the Cloud Run service.

## 1. Owner inputs

The owner supplies these external cloud inputs.

1. The agent identity. `CLOUDSDK_CONFIG` holds the login of `wamn-agent@wamn-dev.iam.gserviceaccount.com` and application default credentials, which `wamn web upload` reads. `KUBECONFIG` names a file of the agent's own. Cluster access must use that dedicated file.
2. The SSD quota. The quota preference `wamn-ssd-us-central1` sets `SSD_TOTAL_GB` in `us-central1` to 200, not 0. The PostgreSQL volume is `premium-rwo` (pd-balanced), which counts against it. A teardown keeps the preference, because it is a project quota. If the preference is missing, the owner sets it again:

   ```bash
   gcloud beta quotas preferences create wamn-ssd-us-central1 --project wamn-dev \
     --service compute.googleapis.com --quota-id SSD-TOTAL-GB-per-project-region \
     --dimensions region=us-central1 --preferred-value 200
   ```

3. Read access for the agent on the Secret Manager secret `identity-resend`, which holds the Resend key. A teardown keeps the secret and the Secret Manager API because they belong to the project. The owner enables the API, creates the secret, and grants the agent read access to it. Write the key to a file with mode `0600`. The third command removes whitespace because identity refuses a key that contains it (`Resend configuration refused`).

   ```bash
   gcloud services enable secretmanager.googleapis.com --project wamn-dev
   gcloud secrets create identity-resend --project wamn-dev --replication-policy automatic
   tr -d '[:space:]' < <file> | gcloud secrets versions add identity-resend --project wamn-dev --data-file=-
   gcloud secrets add-iam-policy-binding identity-resend --project wamn-dev \
     --member serviceAccount:wamn-agent@wamn-dev.iam.gserviceaccount.com \
     --role roles/secretmanager.secretAccessor
   ```

4. Workload Identity grants for the rendered worker accounts.
   Workload Identity authenticates Kubernetes workloads to Google Cloud without service-account keys.
   Grant access to each account below. Do not grant access to an entire namespace. Remove former namespace grants from existing deployments.
   The org chart creates `<org>/wamn-control-<org>`.
   The environment chart creates `<org>--<env>/wamn-host-<org>--<env>` for the shared host group.
   The environment and project Jobs use `<org>--<env>/wamn-env` and `<org>--<env>/<coordinate>-operation`, respectively.
   These grants require the environment accounts to exist. The current `wamn env create` command supports kind.
   Use the project operation ServiceAccount name in the environment namespace, with the `-operation` suffix removed, as the coordinate.

   Set these values for one configured target before you grant access:

   ```bash
   NUMBER=$(gcloud projects describe wamn-dev --format 'value(projectNumber)')
   ORG=<org>
   ENV=<env>
   ENV_NAMESPACE="$ORG--$ENV"
   COORDINATE=<project-coordinate>
   POOL="principal://iam.googleapis.com/projects/$NUMBER/locations/global/workloadIdentityPools/wamn-dev.svc.id.goog/subject/ns"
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

   Grant encrypt and decrypt access on this key to control, the host, and identity.
   Apply the identity grant before you deploy the platform.
   Apply the control and host grants before they use the key.
   Control saves and reads credentials and OAuth state. The host reads credentials and refreshes tokens. Identity saves and reads signing keys.

   ```bash
   for ACCOUNT in "$ORG/wamn-control-$ORG" "$ENV_NAMESPACE/wamn-host-$ENV_NAMESPACE" platform/identity
   do
     gcloud kms keys add-iam-policy-binding oauth-token --project "$KMS_PROJECT" \
       --location "$KMS_REGION" --keyring wamn \
       --member "$POOL/${ACCOUNT%/*}/sa/${ACCOUNT#*/}" \
       --role roles/cloudkms.cryptoKeyEncrypterDecrypter --condition=None
   done
   ```

   [Cloud KMS key creation](https://docs.cloud.google.com/kms/docs/create-key) and [key permissions](https://docs.cloud.google.com/kms/docs/iam) describe these commands.

   Grant registry reads to the accounts that read OCI artifacts:

   ```bash
   for ACCOUNT in "$ORG/wamn-control-$ORG" "$ENV_NAMESPACE/wamn-host-$ENV_NAMESPACE" \
     "$ENV_NAMESPACE/wamn-env" "$ENV_NAMESPACE/$COORDINATE-operation"
   do
     gcloud artifacts repositories add-iam-policy-binding wamn --project wamn-dev --location us-central1 \
       --member "$POOL/${ACCOUNT%/*}/sa/${ACCOUNT#*/}" --role roles/artifactregistry.reader
   done
   ```

   For another target, use its configured repositories and buckets.
   These direct grants need no Google service account or `iam.gke.io` annotation.
   A teardown keeps the grants because IAM owns them.
   The project number of `wamn-dev` is 540250462877.
   [GKE workload authentication](https://docs.cloud.google.com/kubernetes-engine/docs/how-to/workload-identity) describes the direct principal format.

5. The telemetry bucket and its writer. The bucket `wamn-dev-otel` deletes an object 30 days after it lands. The Google service account `wamn-otel` writes to it and reads its metadata, because the collector exporter reads the bucket at start (`storage.buckets.get`). The Kubernetes service account `platform/otel-collector` acts as `wamn-otel`. A teardown keeps all three, because they are a bucket and IAM:

   ```bash
   echo '{"rule":[{"action":{"type":"Delete"},"condition":{"age":30}}]}' > /tmp/otel-lifecycle.json
   gcloud storage buckets create gs://wamn-dev-otel --project wamn-dev --location us-central1 \
     --uniform-bucket-level-access --lifecycle-file=/tmp/otel-lifecycle.json
   gcloud iam service-accounts create wamn-otel --project wamn-dev
   for role in roles/storage.objectCreator roles/storage.legacyBucketReader
   do
     gcloud storage buckets add-iam-policy-binding gs://wamn-dev-otel \
       --member serviceAccount:wamn-otel@wamn-dev.iam.gserviceaccount.com --role $role
   done
   gcloud iam service-accounts add-iam-policy-binding wamn-otel@wamn-dev.iam.gserviceaccount.com --project wamn-dev \
     --role roles/iam.workloadIdentityUser --member "serviceAccount:wamn-dev.svc.id.goog[platform/otel-collector]"
   ```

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
   If the grant is missing, the owner runs these commands.

   ```bash
   NUMBER=$(gcloud projects describe wamn-dev --format 'value(projectNumber)')
   gcloud storage buckets add-iam-policy-binding gs://wamn-dev-web \
     --member "principal://iam.googleapis.com/projects/$NUMBER/locations/global/workloadIdentityPools/wamn-dev.svc.id.goog/subject/ns/hosts/sa/wamn-edge" \
     --role roles/storage.objectViewer
   ```

   For another project, use its project number, `gcp.projectId`, and `gcp.buckets.web`.
   The direct grant uses the Kubernetes service account identity. [GKE workload authentication](https://docs.cloud.google.com/kubernetes-engine/docs/how-to/workload-identity)

9. The firewall rule for edge health probes. It allows TCP port 8080 from `35.191.0.0/16` and `130.211.0.0/22` to the cluster nodes.

10. Read and create access to `gcp.buckets.web` for web uploads.
    The uploader reads the completion index and existing objects before it writes.
    The agent runs `wamn web upload`. Control operation Jobs do not upload web artifacts.
    Grant the agent both roles:

    ```bash
    for ROLE in roles/storage.objectViewer roles/storage.objectCreator
    do
      gcloud storage buckets add-iam-policy-binding gs://wamn-dev-web \
        --member serviceAccount:wamn-agent@wamn-dev.iam.gserviceaccount.com --role "$ROLE"
    done
    ```

Cloud artifact production uses these owner inputs and never creates their grants or budget. If an input is missing, the cloud operation fails.

## 2. Project resources

The teardown keeps these project resources. The owner sets them up once.

- The APIs, quotas, and daily guard that sets every pool to zero nodes at 03:00 New York time.
- The direct `roles/storage.objectViewer` grant on `gs://wamn-dev-web` for `hosts/wamn-edge` (owner input 8).
- The cost guard `wamn-guard` acts once when a budget message crosses a threshold. At 50 percent it only logs, at 90 percent it sets every pool to 0 nodes, and at 100 percent it unlinks billing. It keeps the last threshold of the month in `gs://wamn-dev-tofu-state/guard/state.json`. The first message of a new month resets it.
- The Artifact Registry repository configured by the target holds platform images and product artifacts.
  The layout is `<registry>/wamn/{packages,components,releases}`.
  In `wamn-dev`, the registry is `us-central1-docker.pkg.dev/wamn-dev/wamn`.
  The separate `wamn-kind` repository expires tags after seven days for local test artifacts.
  The repositories were set up with immutable tags. Replacing a package tag requires a registry that permits tag updates.
- The buckets `wamn-dev-web` and `wamn-dev-backups`.
- The VPC `wamn`, its subnet `wamn-us-central1` and the node service account `wamn-nodes`.
- The Cloud DNS zone `wamn-dev` and its records.
- The registry grants for worker accounts and the web bucket grants for the agent (owner inputs 4 and 10).
- The firewall rule that permits ingress traffic to the Rust web front on TCP port 8080.

Run every command as the project owner, with `--project wamn-dev`. The default project of the gcloud configuration can be another project, so a command without `--project` acts on the wrong one.

Enable the APIs:

```bash
gcloud services enable --project wamn-dev \
  compute.googleapis.com container.googleapis.com storage.googleapis.com \
  artifactregistry.googleapis.com iam.googleapis.com cloudquotas.googleapis.com \
  billingbudgets.googleapis.com cloudbilling.googleapis.com pubsub.googleapis.com \
  cloudfunctions.googleapis.com run.googleapis.com cloudbuild.googleapis.com \
  eventarc.googleapis.com cloudscheduler.googleapis.com logging.googleapis.com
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

For GCP envelope encryption, provision the key and grants in [Owner inputs](#1-owner-inputs).
Enable Private Google Access on the node subnet.
Configure private DNS so that `cloudkms.googleapis.com` resolves to the restricted Google API addresses in `199.36.153.4/30`.
The control and host network policies allow HTTPS to those addresses and HTTP to the GKE metadata server.
[Private Google Access](https://docs.cloud.google.com/vpc/docs/configure-private-google-access) and [GKE network policies](https://docs.cloud.google.com/kubernetes-engine/docs/how-to/network-policy) describe these settings.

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
gcloud artifacts repositories add-iam-policy-binding wamn --project wamn-dev --location us-central1 \
  --member serviceAccount:$NSA --role roles/artifactregistry.reader
```

Create the firewall rule for edge health probes (owner input 9).

```bash
gcloud compute firewall-rules create wamn-edge-health-probe --project wamn-dev --network wamn --direction INGRESS \
  --allow tcp:8080 --source-ranges 35.191.0.0/16,130.211.0.0/22
```

Create the registry and the buckets.

```bash
gcloud artifacts repositories create wamn --project wamn-dev --location us-central1 \
  --repository-format=docker --description="wamn images and OCI artifacts"
gcloud storage buckets create gs://wamn-dev-web --project wamn-dev \
  --location us-central1 --uniform-bucket-level-access
gcloud storage buckets create gs://wamn-dev-backups --project wamn-dev \
  --location us-central1 --uniform-bucket-level-access
```

If the owner applies the file bucket policy, it aborts incomplete multipart uploads after one day. [File bucket policy](../../deploy/gcp/file-bucket-lifecycle.json)

Apply the registry and web bucket grants in owner inputs 4, 8, and 10.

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

## 3. Teardown

Get the owner's approval before teardown because it deletes `wamn` and all of its databases.
Keep the project resources from sections 1 and 2.

List the disks. Write down the names of the `pvc-*` disks of the cluster.

```bash
gcloud compute disks list --project wamn-dev --format="table(name,sizeGb,users.basename(),description)"
gcloud container clusters delete wamn --project wamn-dev --zone us-central1-a --quiet
gcloud container clusters list --project wamn-dev
gcloud compute disks list --project wamn-dev --format="table(name,sizeGb,users.basename(),description)"
```

The disks for `wamn-pg-1`, the data and resolver volumes of each `wamn-nats` member, and `otel-collector-queue` stay after the delete.
The collector's [volume claim](../../deploy/charts/platform/values-gcp.yaml) requests `1Gi`.
Delete each one by name, one command for each disk:

```bash
gcloud compute disks delete <pvc disk name> --project wamn-dev --zone us-central1-a --quiet
```

If the network endpoint group `wamn-edge` remains after cluster deletion, delete it by name.

```bash
gcloud compute network-endpoint-groups delete wamn-edge --zone us-central1-a --project wamn-dev --quiet
```

Last, make sure that no load balancer resource remains.
Any load balancer resource left in the project can continue to incur charges.
Each line must show an empty list.
The check lists Certificate Manager resources only if its API is enabled.

```bash
(
  certificate_manager_api=$(gcloud services list --enabled --project wamn-dev \
    --filter='config.name=certificatemanager.googleapis.com' --format='value(config.name)') || exit $?
  resources=("compute forwarding-rules" "compute target-https-proxies" "compute url-maps"
    "compute backend-services" "compute health-checks" "compute addresses"
    "compute network-endpoint-groups")
  if [[ -n "$certificate_manager_api" ]]; then
    resources+=("certificate-manager certificates" "certificate-manager maps"
      "certificate-manager dns-authorizations")
  fi
  for entry in "${resources[@]}"; do
    read -r group resource <<< "$entry"
    names=$(gcloud "$group" "$resource" list --project wamn-dev --format='value(name)') || exit $?
    printf '%s: %s\n' "$entry" "$names"
  done
)
```

## 4. Platform deployment boundary

GCP and kind use the same platform artifact set and prepared chart contract.
`cargo xtask build-platform` builds and pins the shared images and the role components.
The GCP values file names the web bucket. BuildKit runs on the calling machine.
The prepared chart supplies the pinned control image for the system SQL Job in namespace `platform`.

Use the target's configured registry for artifact production and publication.
Loopback registries use HTTP.
[Building](building.md#platform-artifacts) describes artifact production.

[Deployment](deployment.md#local-platform) describes prepared chart deployment, status, access, and cleanup on kind.
Public ingress, web uploads, telemetry, and production policies still need cloud verification.
Use the prepared chart bundle and the cloud credentials described above.

Follow the deployment steps to set `registryEgress` and install the prepared bundle. [Google Cloud platform](deployment.md#google-cloud-platform)
The infrastructure chart installs cert-manager. The platform chart creates the edge Service with an annotation.
GKE uses the annotation to create the `wamn-edge` network endpoint group, which lists the endpoints that serve edge traffic.

## 5. Operations

### Restore node pools after the daily guard

The guard scales each pool to zero at 03:00 New York time.
Restore the approved node pool sizes in GKE.
After the pools resume, wait for `wamn-pg-1` and `wamn-nats` to be ready.
After pod replacement, reopen port-forwards.

### Pause

Scale the node pools to zero in GKE. The PostgreSQL volume keeps its data.

### Application operations

Control sends invitations through `user.invite`. If identity uses local mail, it writes the invitation to its local file.
For Resend delivery, set `identity.resendSecret` and `identity.resendFrom` in the platform values.
The named Kubernetes Secret in `platform` must contain the Resend key under `api-key`.
[Deployment](deployment.md) describes separate application and invitation commands.

See [Recover a lost CDC slot](backup-and-recovery.md#recover-a-lost-cdc-slot).

### Rotate the Resend key

Write the new Resend key to a private file with mode `0600`.
Add it as a Secret Manager version:

```bash
tr -d '[:space:]' < <file> | gcloud secrets versions add identity-resend --project wamn-dev --data-file=-
```

Update the Kubernetes Secret that `identity.resendSecret` names.
Restart the identity pods so that each pod reads the new key at startup.
Keep the old key active until the replacement serves a successful recovery request.

### Deactivate a project deployment

`wamn env deactivate-project ORG/ENV/PROJECT` uninstalls releases and removes credentials, streams, and replication slots. It marks the registry deployment inactive and removes its project env memberships.
Pass `--data` to also remove the retained database and its roles.
