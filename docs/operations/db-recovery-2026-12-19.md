# A project database that cannot start: report, 2026-12-19

Branch `db-recovery` from main `772899132`, pushed, not merged. The branch has no product code change.

The measurements come from one kind cluster with one environment and one project. The project has one PostgreSQL instance with 100m of CPU and 256Mi of memory. The platform is 0.1.159 with CloudNativePG 1.30.3 and PostgreSQL 19.0.

A probe read the Cluster, the pod, PostgreSQL and the application each 1 to 2 seconds. All times are UTC. The machine has 8 CPUs, and other work ran on it. The load average from 23:37 to the end was between 19 and 41. During the failure, a TCP connection to a healthy database on the same machine took 11 to 27 ms. Each failure below has a recorded cause that is not the load.

## A value that prevents a start

The value is `huge_pages: "on"`. PostgreSQL then requires huge pages, and the node has none. WAMN checks only the names of parameters, and `huge_pages` is not in its `REQUIRED` table. CloudNativePG accepts the value because the name is not on its fixed list. The value needs a restart.

| Item | Result |
| --- | --- |
| env apply | exit 1 after 612.5 s |
| Error | `Configure project fixture failed. Run env apply again to continue.: wait for /apis/postgresql.cnpg.io/v1/namespaces/…/clusters/…: deadline has elapsed` |
| Where it stops | `wait_database` (crates/env/src/env/release.rs:569), with its limit of 600 s |
| Helm release | revision 3, `deployed`, with the bad value |
| PostgreSQL | stopped 190.5 s after the start of apply, then `FATAL: could not map anonymous shared memory: Cannot allocate memory` |
| Cluster phase | `Primary instance is being restarted in-place` until the recovery |
| Cluster conditions | Ready False `ClusterIsNotReady` for generation 2. Initialized, ConsistentSystemID and ContinuousArchiving stay True |
| Pod | phase Running, container running, not ready, 0 restarts. No PostgreSQL process is in it |
| New start attempts | none in the 11 minutes before the pod deletion |
| Application | reads succeed for the first 190 s, apart from single 503 answers. Then each read returns 503 |

The first 190 s are the smart shutdown of CloudNativePG. It keeps the open connections and refuses new ones for 180 s. Then a fast shutdown closes them.

The error of env apply does not contain the PostgreSQL error. Only the pod log has it.

## The correction through env apply

The file has `huge_pages: "off"`. Each try starts about one minute after the end of the try before it.

| Try | Start | Exit | Duration | Cluster value after it | Helm revision |
| --- | --- | ---: | ---: | --- | --- |
| 1 | 23:37:14 | 1 | 12.2 s | `on`, generation 2 | 3, unchanged |
| 2 | 23:38:33 | 1 | 11.3 s | `on`, generation 2 | 3, unchanged |
| 3 | 23:39:51 | 1 | 12.4 s | `on`, generation 2 | 3, unchanged |

All three tries stop at the same place, before Helm. The corrected value never reaches the Cluster.

| Step | File and symbol |
| --- | --- |
| Caller | crates/env/src/env/refresh.rs:449 `apply_project` |
| Reads the installed packages for the publication | crates/env/src/env/operation.rs:713 `publication_selection` |
| Opens the project connection | crates/env/src/env_sql_effects.rs:1489 `installed_packages_in_database` |
| Stops after one try of 5 s | crates/postgres/src/connection_options.rs:191 `connect` |

The error is `Configure project fixture failed. Run env apply again to continue.: database connect and login to …-rw.….svc.cluster.local:5432 timed out after 5s: deadline has elapsed`. The database Service had no ready endpoint at that time.

A second stop is behind the first one. From the code, `require_runs_finished` (crates/env/src/env/release.rs:238) also needs the project database. It waits 120 s in `wait_project_connection` and then fails. No try reached it.

## Recovery without a platform change

| Action | Result |
| --- | --- |
| Delete the pod | no recovery. The new pod gets the same FATAL error at each start, then `CrashLoopBackOff` |
| `kubectl patch` of the Cluster with `huge_pages: "off"`, after the pod deletion | PostgreSQL accepts connections after 12 s, and Ready is True after 14 s |
| env apply with the same file (`off`) | exit 0 after 19.7 s. The value `off` stays in effect |
| env apply with another valid value (`try`) | exit 1 after 14.0 s, and again after 15.9 s. Helm reports `conflict with "kubectl-patch"` on the parameter. The value stays `off` |
| Remove the `kubectl-patch` entry from `metadata.managedFields`, then env apply with `try` | exit 0. The value `try` is in effect |
| Break the database again with `on` through env apply | exit 1 after 611.9 s, the same error |
| `helm rollback` of the project release to the last good revision, without a pod deletion | the Cluster has the good value at once. No recovery in 85 s, because the pod still runs without PostgreSQL |
| Then delete the pod | PostgreSQL accepts connections after 10 s, and Ready is True after 18 s |
| env apply with the same valid file | exit 0 after 15.3 s. The value of the file stays in effect. No ownership conflict |

The patch makes `kubectl` a second owner of the field. Helm then refuses a different value, because WAMN runs Helm with `--server-side=true` and without `--force-conflicts` (crates/kubernetes/src/helm.rs). An apply with the same value does not show this problem.

The recovery thus has two parts: a correct value in the Cluster and a new pod. The rollback goes through Helm, so it adds no second owner. A rollback also returns all other values of the project release to the older revision, until the next env apply.

Each of these actions needs direct access to the cluster. WAMN has no command for them.

## The schema step during a restart

Each try changes `shared_buffers`, which restarts the primary. Every env apply also runs the project schema step, `project_setup::install_project`. The times are seconds from the start of the apply.

| Try | `shared_buffers` | Cluster changed | Ready False | PostgreSQL started | Ready True | First schema session | Apply returned |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- |
| 1 | 64MB | 12.2 | 12.2 | 194.7 | 198 | 199.6 | 211.8, exit 0 |
| 2 | 80MB | 8.2 | 9.2 | 190.7 | 194 | 199.1 | 206.4, exit 0 |
| 3 | 96MB | 8.1 | 9.1 | 190.3 | 194 | 201.1 | 209.7, exit 0 |

The schema step waited in all three tries, so there is no error text. The wait is `wait_database`. It accepts Ready only for the current generation of the Cluster.

In tries 2 and 3, the probe saw the new generation while Ready was still True for the old one, for about 1 s. The generation check in `cluster_ready` (crates/kubernetes/src/deployment_components.rs) covers that period. In each try, the first Ready condition for the new generation was False.

Three tries do not exclude the race. If CloudNativePG reports Ready for the new generation before it starts the restart, the schema step can still meet a database that stops. This run did not show that order. It also did not test a placement change, which is the case of `wamn-gmddn`.

An apply that starts while the database is down does not wait. It stops before Helm, as in the second section.

## Possible corrections

This list has no preference. The first two corrections bring the value to the Cluster, but the second break shows that this alone is not enough. The pod without PostgreSQL must also go.

| Correction | What it gives | What it costs |
| --- | --- | --- |
| Use the saved publication selection and skip the connection, if the Cluster is not Ready | a corrected apply reaches Helm | the run check also needs the database, so it must be skipped or weakened. The saved selection can be old |
| Send the Cluster parameters in their own Helm step, before the project connection | the correction reaches the Cluster in the normal command | the restart happens before the check for active runs. One more Helm step and one more failure state |
| A separate recovery command that changes only the parameters and waits | the normal apply keeps all its checks | a new command, its authorization and its documentation. The operator must know when to use it |
| Return to the last good revision after `wait_database` fails | the database comes back without an operator | a second restart. No help if the worker Job stops first. The file and the Cluster then differ |
| Start PostgreSQL with the new parameters in a test pod before Helm | most bad values never reach the Cluster | one more pod and more time for each parameter change. A value that depends on the node or the data can pass |
| Refuse known values such as `huge_pages: "on"` | a fast and clear error | a list to maintain. It does not help with unknown values or other causes |
| Delete the pod if the Cluster value changed and the pod runs without PostgreSQL | completes each correction that only changes the Cluster | WAMN takes over a task of CloudNativePG. The test for a pod without PostgreSQL must not delete a slow but healthy one |
| Document the manual recovery | no code change | cluster access, manual work and the ownership conflict stay |
| Run Helm with `--force-conflicts` for the Cluster | no conflict after a manual patch | Helm overwrites changes of other owners without a message |
| Put the PostgreSQL log error in the env apply error | the operator sees the cause | a read of pod logs by the worker, with a filter for data. No recovery by itself |
| Compare the postmaster start or the pending restart after Ready | closes the remaining race of the schema step | more queries and a new wait. The database block of 2026-12-14 removed a similar comparison |
| Retry the schema step if the connection closes | a late restart does not fail the apply | each statement must be safe to run again |

## Records

Record path: `/var/tmp/wamn-records/db-recovery/772899132`.

It has the probe log, the output of each apply, the state after each step and the PostgreSQL logs. It also has the machine load and the source of the measuring test. The test is not on the branch. A search of the records found no token, password or private key.

The test process ended with exit 101 after the last measurement. Its evidence step reads all traces of the run and has a limit of 30 s. The run lasted 54 minutes, and the step stopped after 28.9 MB. All results above were on disk before that step.
