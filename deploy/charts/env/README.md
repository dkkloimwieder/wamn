# Environment chart

Set `org` and `env` to identify the environment.
Set `namespace` to the environment namespace from the registry. The host compares it with the pod namespace and reports that namespace to the runtime. The chart renders the host group from the selected image, placement, `drainBoundSeconds`, `guestPoolSize`, shared endpoints and eligible `projects`. With no eligible projects, the chart omits the host group.
Set `coreInstances` to render the host flag `--core-instances`. Null renders no flag, and the host uses its default.
Helm uses server-side apply and skips CRD installation. The infrastructure chart provides the runtime resource types.

The chart mounts one host settings file and the project database credentials. The host listens on the port from the platform's `workloadNetwork.hostHttpPort` value. The environment chart allows traffic on that port from the edge and uses each project's database cluster name to allow database egress.
Application releases supply public integration egress rules for the host group.
If the platform sets `objectStore`, the chart passes its origin to the host and allows egress to its CIDR and TCP port pairs.
The `s3` connection supplies the credential.
