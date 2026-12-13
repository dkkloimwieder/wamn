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
If backups are configured, Helm creates an ObjectStore and ScheduledBackup for the project generation.
Helm keeps the live Cluster and ObjectStore unless `env deactivate-project --data` removes them.
To restore into a separate release, see [Backup and recovery](../../../docs/operations/backup-and-recovery.md).
The CDC reader mounts its client certificate, key, and `ca.crt` from its login Secret under `/etc/wamn/db/<login-secret>/`.
Operation Jobs fetch these files from the project login Secret and stage them in their own volume.

The `controlLogin` values name the control ServiceAccount and its permission to read the platform login Secret.
The Secret contains the client certificate, key, and server CA.
The project NetworkPolicies allow its host group, control, the worker Jobs, and its CDC reader to reach the project database.
Set `networkPolicy.objectStorage` to the CIDR and TCP port pairs that the database and backup process use.

Project upgrades omit the Helm wait flag. The worker reads the Database, certificates, and CDC reader Deployment by name.
The worker creates an empty SQL publication before it creates the replication slot.
The chart declares a CloudNativePG Publication only when the project captures tables.
When the last table disappears, Helm removes that object. The `retain` policy keeps the SQL publication. The reader waits up to 120 seconds for its slot before it starts replication.

Set `cdcReader.pause` to stop the CDC reader without removing its configuration.
The recovery Job pauses the reader before repairing the replication slot.
The close Job records resynchronization before it starts the reader again.
Deployment keeps the reader paused while the registry records an open gap.
When environment apply replaces a CDC credential, it sets the new public key in the reader pod annotations. The change restarts the reader. The recovery Job obtains its own short-lived NATS credential.
