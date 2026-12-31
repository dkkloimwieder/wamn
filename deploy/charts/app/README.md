# Application chart

Set `namespace` to the environment namespace from the registry. Helm uses server-side apply and skips CRD installation for application installs and upgrades.

Each application release has one route workload. Its ingress configuration comes from `route.config`.
The HTTP Service publishes the app and project names and the release digest in the `wamn.dev/web-release` annotation.
The [project chart](../project/README.md) publishes the web client version, so a rollback of the app release keeps the web client.
The workload uses the HTTP Service DNS name as its Host binding.

Each application release records its top package OCI digest in the WorkloadDaemonSet annotation `wamn.package-digest`.
The annotation `wamn.release-revision` records the revision that rendered the live content.
The WorkloadDaemonSet runs one instance on each host that matches `hostGroup` and the project label.
Rust supplies the label key in `projectHostLabel` and its value in `projectHostLabelValue`.
The operator compares only the template spec, so the route component configuration includes the content revision. Each release then replaces every instance.
When Helm rolls back to a revision, it restores the saved manifest and its annotations.
Status reports the content revision from the restored annotation.
If revision 3 restored revision 1, a rollback to revision 3 makes status report revision 1.

Without `--revision`, the worker selects the revision immediately before the latest Helm revision.
The selected revision can be a rollback entry.
The worker reads the package digest and `wamn.app` configuration from the WorkloadDaemonSet in the saved manifest.
It uses that configuration to check enabled workflows before it runs Helm rollback.
Application upgrades and rollbacks use `--wait=watcher`. The environment worker Role grants `list` and `watch` on the non-Secret resources the watcher observes.
Application upgrades also use `--rollback-on-failure`. Automatic and manual rollback both keep committed SQL migrations.
A revision selected for explicit rollback must include a mounted app route on its HTTP Service.

After Helm reports success, each WorkloadDaemonSet template must carry the selected package digest and content revision.
The WorkloadDaemonSet must report Ready, and its status must show every desired host ready and updated.
The runtime operator does not record which generation that status describes, so the worker also reads the Workloads that the WorkloadDaemonSet controls.
The worker counts Ready Workloads that carry the selected package digest and content revision. It skips Workloads being deleted.
The count must equal the number of desired hosts times `replicasPerHost`.
A Workload on a host that is down does not count and does not fail the check.
If the check fails after an upgrade, the worker rolls back to the previous Helm revision. It checks the restored release before reporting the rollback.
If the check fails after a first install, the worker uninstalls the release and reports the failure.

At the start of a deploy or rollback, the worker recovers pending Helm releases. It uninstalls an interrupted first install and lets Helm select the previous revision for other pending releases.

Deploy uses the `workflow` NATS binding for the workflow service.

Each release with wasm integration authorities or bound host HTTP connections adds one egress policy for its environment's host group.
The deploy resolves each authority to its explicit TCP port or the default socket port for its scheme.
For a host HTTP connection, `connectionPorts` holds the ports of its primary authority and its OAuth `token_authority`.
Policies add up across releases and Helm removes a release's policy on uninstall.
The app chart receives the fixed IPv4 exclusions from the platform. wash-runtime enforces each integration's `allowedHosts`.
