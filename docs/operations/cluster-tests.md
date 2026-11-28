# Cluster tests

The cluster journeys in `wamn-journey-tests` run against an installed kind platform.
The journeys apply environments and deploy applications through `wamn`.
See [development on kind](running-tests.md#development-on-kind) for platform setup and test commands.

Choose an [output directory](running-tests.md#capture-a-run) and follow the [cleanup](running-tests.md#cleanup) procedure.
[Removed coverage](running-tests.md#removed-application-cluster-coverage) lists the combinations that have no replacement.

### Deployed queue recovery on wamn-dev

This manual case shows what the durable queue does after a host stops during a run.
It runs on the deployed wamn-dev environment, not on a kind cluster.
Use a published workflow with a final Cloud Storage write and no SQL steps.
Stop the host while the run shows `running`, before it writes the object.

Send SIGKILL to the `wamn-host` process from a node debug pod.
A forced pod delete is an operator action, so the case does not use it.
This query reads the run and its queue row once a second:

```sql
SELECT r.status, r.updated_at, q.lease_generation, q.attempts, q.lease_owner, q.lease_expires_at
  FROM wamn_run.run AS r
  LEFT JOIN wamn_run.run_queue AS q USING (run_id)
 WHERE r.run_id = '<run id>';
```

The container restarts in the same pod. The run waits for its old lease to expire.
The lease lasts 30 seconds (`LEASE_TTL` in `services/host/src/host/workflow.rs`).
The restarted host then leases the run again with the next lease generation, and the run completes.
Its queue row is gone.
The bucket holds one object for the run because the stopped attempt wrote none.
The run is `completed` with no failure type, and it needs no operator action.
