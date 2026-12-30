# Project chart

Set `namespace` to the environment namespace from the registry. Helm uses server-side apply for project installs and upgrades.
The PostgreSQL container memory limit follows the project memory request.

The chart creates the project's CloudNativePG Cluster, Database, login Secrets, and operation ServiceAccount. The operation Role names project login Secrets and declared application resources. A RoleBinding in the environment's Helm namespace grants access to release records.
That ServiceAccount reads the named login Secrets and the system database CA ConfigMap. Each project login Secret supplies its own `ca.crt`.
The account can read each declared application's workload to resolve the live package digest.
The environment worker uses Helm for environment apply and project deactivation.
During reset, the project operation Job uses Helm to upgrade the project and host releases.
CloudNativePG creates the database at bootstrap. The Database resource installs the extensions.
`env apply` derives the Cluster name and login Secret names from the registered project generation.
It sets connection limits for four managed logins. The application and platform limits depend on the environment setting `host_pods`.
The environment file provides sizing. The installation values provide the image and object-storage connection.
The chart uses `cluster.storage` for the disk size and `cluster.storage_class` for the Kubernetes StorageClass.
If `cluster.storage_class` is absent, Kubernetes uses its default storage class.
Set `cluster.nodeSelector` and `cluster.tolerations` to place every database instance. Env apply and env refresh set them from the platform `nodeRoles` value.
With backups on, Helm creates an ObjectStore and a ScheduledBackup named `<cluster>-backup`.
With backups off, a recovered project keeps its ObjectStore and has no ScheduledBackup.
Helm keeps the Cluster and ObjectStore when it removes the release.
`env restore` replaces the retained Cluster. `env deactivate-project --data` removes both resources.
Only database Clusters use the environment account `wamn-database`.
The ObjectStore uses `s3://<bucket>/<cluster>` or `gs://<bucket>/<cluster>`.
The first archive uses the Cluster name.
For a restore, `cluster.recovery.archive` names the source.
`env restore` sets `cluster.archive` from the UTC start time, for example `<cluster>-r20261229t195000000000`.
Set `cluster.recovery.targetTime` to stop at a specific time.
Keep the recovery settings on later applies.
For manual row repair, use a separate release with the source cluster values and top-level `recovery`.
The repair Cluster writes to the `<cluster>-restore` archive.
Use an empty archive for each repair.
The CDC reader mounts its client certificate, key, and `ca.crt` from its login Secret under `/etc/wamn/db/<login-secret>/`.
Operation Jobs fetch these files from the project login Secret and stage them in their own volume.

The `controlLogin` values name the control ServiceAccount and its permission to read the platform login Secret.
The Secret contains the client certificate, key, and server CA.
The project NetworkPolicies allow its host group, control, the worker Jobs, and its CDC reader to reach the project database.
The worker copies `objectStore.egress` into `networkPolicy.objectStorage` for backup and recovery.
Pass these rules to the manual repair release too.

The Service in `webClients.name` publishes the web client versions of the project in its `wamn.dev/web-clients` annotation.
`webClients.apps` holds the client package and web digest of each active app that has a client.
The Service is headless and has no ports and no selector, so it carries no traffic. It exists only because web can read Services.
Every render uses the saved client versions. `env apply` changes them. An app deploy, stop or rollback does not.
To go back to an older client, apply its web digest again.
The operation Role can read and patch this Service by name.

Project upgrades omit the Helm wait flag. The worker reads the Database, certificates, and CDC reader Deployment by name.
The worker creates an empty SQL publication before it creates the replication slot.
The chart declares a CloudNativePG Publication only when the project captures tables.
When the last table disappears, Helm removes that object. The `retain` policy keeps the SQL publication. The reader waits up to 120 seconds for its slot before it starts replication.

Set `cdcReader.pause` to stop the CDC reader without removing its configuration.
The recovery Job pauses the reader before repairing the replication slot.
The close Job records resynchronization before it starts the reader again.
Deployment keeps the reader paused while the registry records an open gap.
When environment apply replaces a CDC credential, it sets the new public key in the reader pod annotations. The change restarts the reader. The recovery Job obtains its own short-lived NATS credential.
