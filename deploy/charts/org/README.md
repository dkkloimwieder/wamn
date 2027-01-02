# Org chart

The org chart declares the org namespace, base RBAC and default-deny ingress and egress.
The platform uses `wamn.dev/org` for org control and `wamn.dev/org-workloads` for services shared by org and env workloads.
The chart sets Pod Security enforcement and warnings to `restricted` in the org namespace.
Set `org` to the registry org slug. The platform, hosts, cert-manager, default, kube-* and wamn names are reserved.
`wamn env create` applies the resource quota and container defaults to each env namespace using the system database settings.
If the registry marks the env as prod, the command applies `wamn.dev/prod=true` to its workload namespace.

`wamn org create` sets `controlName` and `controlAccount` from the org slug.
For a direct Helm install, set `controlName` to `c-<org>`.
Set `controlAccount` to `wamn-control-<org>`.

`wamn org create` finds the API server destinations and sets `networkPolicy.apiServer`.
It reads the required `registryEgress` list from `wamn-org-inputs` and sets `networkPolicy.registry`.
For direct Helm installs, set both lists with `cidr` and TCP `port` pairs for this installation.
Include addresses and ports used before and after Service translation where the network plugin requires them.
Environment and project releases supply the policy rules for their host groups, project databases, and CDC readers.

`wamn org create` creates and uses `wamn-helm-<org>` as the Helm release namespace.
Environment workers store their release records in their own Helm namespace.
Set `control.image` and `control.configuration` to deploy the org's control service and render its settings file. Pass the platform's `global.identityIssuer` and `global.nats.schedulerUrl` as `identity_issuer` and `nats_url`.
Set `control.configuration.nats_members` to the numeric value of `data.natsMembers` from `wamn-org-inputs`.
For a direct Helm install, read `data.workloadNetwork` from the platform's `wamn-org-inputs` ConfigMap.
Decode its JSON and set the resulting object as `control.configuration.workload_network`.
The chart allows control to reach public IPv4 on TCP port 443 and uses `excludedIpv4Ranges` from that object.
The control API and the console use `mgmt.<org>.<base>`. The `wamn org create` command reads the domain and provider from `wamn-org-inputs`.
On kind, the org release owns an Ingress and a Certificate in `hosts`.
The certificate covers `<org>.<base>` and `*.<org>.<base>`. The shared `wamn-edge-ca` Issuer signs it.
For a direct Helm install on kind, set `provider: kind`.
The command also reads `appChart` from that ConfigMap and sets the `chart` value in the control configuration.
Set `registry` and `control.configuration.registry` to the org origin for packages and application components.
Set `control.configuration.platform_registry` to the platform origin for integrations.
Use the registry address that pods can reach for both origins.
For Artifact Registry, the org repository is `org-<org>` in the same project and location as the platform repository.
For other registries, append `/org-<org>` to the platform origin.
On GCP with Artifact Registry, set `publishAccount` to `wamn-publish-<org>`.
The chart allows control to request a token for this account only.
Set `control.configuration.push_identity.project` to the cluster project ID and `cluster_issuer` in the same object to `https://container.googleapis.com/v1/projects/<projectId>/locations/<zone>/clusters/<clusterName>`.
For other installations, leave `publishAccount` empty and omit `push_identity`.
Pin `control.image` by digest. Set `control.platformUi` to publish the UI release at that host.
The control Service publishes its release digest and UI pin in the `wamn.dev/web-release` annotation. Web serves the UI on the management and application hostnames. Only management serves administrative routes.
Control mounts its login from the Secret named by `controlLoginSecret`.
The org chart creates the Secret with type `Opaque` and no data.
The SQL Job in `platform` writes the username and password.
`wamn org create` supplies the Secret and SQL account names.
For a direct Helm install, set `controlLoginSecret` to `wamn-control-db` and `orgSqlAccount` to `wamn-org-sql`.
On kind, create `wamn-registry-pull` in the org namespace before you run `wamn org create`.
See the [deployment steps](../../../docs/operations/deployment.md) for the org namespace ownership metadata.
Then `wamn org create` upgrades the release with the Job UID to restart control.
`wamn org create` copies the platform's `identity.oauthEncryption` to `control.configuration.oauth_encryption`.
For local encryption, control reads `wamn-oauth` from the environment namespace.
trust-manager writes the public identity, NATS, and system database roots to ConfigMaps in the org namespace.
`wamn org create` waits for these ConfigMaps before it checks the control rollout.
On kind, it also waits for the org certificate after the SQL Job succeeds.
