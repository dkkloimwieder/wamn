# Recover a project database that does not start

Use this page when a project database accepts no connections and does not come back by itself.

`wamn env apply` undoes its own change if the database does not start with new PostgreSQL parameters. [Project database parameters](deployment.md#project-database-parameters) describes that. The undo does not cover these cases:

- The worker Job stopped before it finished the undo, or the undo itself failed.
- The apply changed the database, but not its parameters, for example only the memory. The apply then fails with a plain timeout and the Cluster keeps the change.
- The database was already down when the apply started, for another reason. The apply then stops before Helm and cannot correct the database.

You need `kubectl` and `helm` with access to the environment namespace and its Helm namespace.

## Find the cause

1. Set the namespace of the environment.

   ```sh
   namespace="<org>--<env>"
   ```

2. List the database Clusters and their pods.

   ```sh
   kubectl -n "$namespace" get clusters.postgresql.cnpg.io
   kubectl -n "$namespace" get pods -l cnpg.io/podRole=instance -L cnpg.io/cluster
   ```

3. Set the Cluster that is not ready and its pod.

   ```sh
   cluster="<cluster name>"
   pod="<pod name>"
   ```

4. Read the PostgreSQL error before you delete a pod. Kubernetes removes the log together with the pod.

   ```sh
   kubectl -n "$namespace" logs "$pod" -c postgres | grep FATAL
   ```

If the error names a cause outside the configuration, for example a full volume, correct that cause first.

## Return to the last good values

1. Make sure that no worker Job runs. A Job that still runs can do the undo itself.

   ```sh
   kubectl -n "$namespace" get jobs
   ```

2. Read the name and the namespace of the project release from the Cluster.

   ```sh
   release="$(kubectl -n "$namespace" get clusters.postgresql.cnpg.io "$cluster" \
     -o jsonpath='{.metadata.annotations.meta\.helm\.sh/release-name}')"
   helm_namespace="$(kubectl -n "$namespace" get clusters.postgresql.cnpg.io "$cluster" \
     -o jsonpath='{.metadata.annotations.meta\.helm\.sh/release-namespace}')"
   ```

3. List the revisions. Compare the database parameters of the last revision with those of the revision before it.

   ```sh
   helm -n "$helm_namespace" history "$release"
   helm -n "$helm_namespace" get values "$release" --revision "<revision>"
   ```

4. If the last revision changed the database, roll back to the last revision with which the database ran. Do not select a revision with the status `failed`.

   ```sh
   helm -n "$helm_namespace" rollback "$release" "<revision>" --server-side=true
   ```

5. Delete the pod that is not ready. CloudNativePG makes a new pod with the same volume. The rollback alone does not bring the database back, because the old pod can stay in Running without a PostgreSQL process.

   ```sh
   kubectl -n "$namespace" delete pod "$pod"
   ```

6. Wait for the Cluster. In the [measured run](db-recovery-2026-12-19.md), it was ready 18 seconds after the deletion.

   ```sh
   kubectl -n "$namespace" wait --for=condition=Ready "clusters.postgresql.cnpg.io/$cluster" --timeout=10m
   ```

7. Correct the environment file, then run `wamn env apply --env env.yaml`. Do this before the next `wamn platform rollout`. WAMN still holds the settings of the failed apply, and a rollout applies them again.

## Do not patch the Cluster

Do not correct the Cluster with `kubectl patch` or `kubectl edit`. The database comes back, but `kubectl` then owns the field that you changed. The next apply with a different value for that field fails in Helm with `conflict with "kubectl-patch"`. Each later apply fails in the same way until you remove that owner from the `metadata.managedFields` of the Cluster. A Helm rollback keeps Helm as the only owner.

## Limits

This procedure was measured on kind with one database instance. It was not tested with two or more instances.

The undo of `wamn env apply` cannot tell a slow start from a failed one. It also undoes a parameter change if a healthy start takes longer than the wait of 600 seconds.
