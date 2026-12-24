# Workflow operations

Workflow commands connect to the application host and require its `admin` role.
[Sign in with the CLI](deployment.md#sign-in-with-the-cli) for the org that owns the application.
Pass the HTTPS application API base URL, including `/<project>/<app>/api`, in `--app-url`.

## Author and enable a workflow

Write a format 0.3 graph with one entry node. The entry chooses Request, Schedule or Data change.
A Request declares a path such as `/orders/create`. Calls use POST with a JSON body at `/<project>/orders/api/flow/orders/create` for the application named `orders`.
Give each end of a Request path a Response node.
A Schedule declares a five-field UTC cron. A Data change entry names the source package, entity and row operations.
Specify `--execution-role` for a Schedule or Data change workflow. A Request with no execution role runs as its caller.

```bash
wamn workflow author --app-url "$APPLICATION_URL" --document orders-flow.json
wamn workflow enable --app-url "$APPLICATION_URL" --workflow-id orders --version 1
wamn workflow list --app-url "$APPLICATION_URL"
```

The host resolves each call by sibling name and export key in the live workload’s `wamn.app`.
For a Request, grant `wamn-workflow:<app>/<workflow_id>` to each role that can call it.
The host returns the Response status and body. It waits up to 30 seconds.
Use `workflow disable` with the same flags as `workflow enable` to stop new admissions.
For Data change, enable creates the workflow's pull consumer. Disable removes it after the database commits.
If a replacement needs a different consumer filter or start sequence, disable the current version before enabling the replacement.

## Upgrade Data change workflows

1. Before the platform rollout, pause writes and let pending deliveries finish if you cannot skip changes. Record and disable every enabled Data change workflow in every app of the affected environments.
2. Wait for environment refresh to finish and verify that all readers and host pods run the new version. Refresh updates active readers before hosts. An old reader ignores transaction metadata with `app`, so those events have no user and depth zero. An old host ends delivery of an event with `app`.
3. Redeploy every app with the new platform bundle. The application chart supplies the workflow service, which must match the host version. Plan for downtime until they match. Deploy the first package with a handler only after refresh.
4. Enable the workflows you disabled, then resume writes. This creates new consumers with one exact [subject](../architecture/platform-services.md#events) filter per operation, including the package and model.

The new consumer starts after the stream position recorded at enable. It skips changes made while disabled.
If a stored version has a condition, move the check to the first node after entry and save a new version without the condition before enabling it.
A run admitted before the upgrade from a version with a condition fails during recovery.
The workflow input is the whole event. Use `op` for the operation.

For a platform rollback, disable Data change workflows again and restore app releases without handlers and with the workflow service that matches the old host.
An old host cannot read a `wamn.app` with handlers. Rolling back the platform leaves retained events unchanged.
Wait until the old readers and hosts are in place before enabling workflows, so the new consumers skip retained events with `app`.

Events without `app` still work with the new host. A message in an incompatible older format ends delivery like any permanent refusal.
The host logs one error with the subject and message ID. Storage faults count toward the [delivery limit](../architecture/platform-services.md#data-change-delivery).

## Write through SQL

Bind the user in the same transaction as the write. In a fresh psql session, enter the user's principal UUID and put the statements before `COMMIT`.

```sql
\prompt 'User principal UUID: ' principal_id
BEGIN;
SELECT set_config('wamn.principal_id', :'principal_id'::uuid::text, true),
       set_config('wamn.operation', 'direct-sql', true);
-- Write the rows here.
COMMIT;
```

Leave the app unset. The trigger supplies the user and depth zero for the transaction.
SQLSTATE `55000`, `actor-required`, means the statement had no bound user. Roll back and repeat the transaction with the user set.

## Find a failing handler

Search the host logs of every app that runs the package. Follow the handler, subject and message ID across pods.
Each retry warning gives the target, delivery count and reason.
Look for one `ended Data change delivery` error when delivery stops.
A permanent refusal ends immediately. Otherwise 32 failed deliveries end the attempt to process that message, even during a long database outage.

Removing the handler package from one app leaves other apps on the same consumer.
When the last app stops pulling, the host leaves the consumer in place. JetStream removes it after seven inactive days.
Reinstalling after removal of the consumer starts with new messages. Earlier events are skipped.

## Run now

Use `--run-as admin` to run as the caller. If the workflow declares an execution role, use `--run-as workflow` to select that role.

```bash
wamn workflow run --app-url "$APPLICATION_URL" --workflow-id orders \
  --run-as admin --idempotency-key batch-42 --input orders-input.json
```

The command returns the run ID after admission. Read the result in `wamn_run.run`.
The run records the graph hash, executing principal and role, and invoker.
The same invocation, key and input return the first run ID. Reusing the key with another input refuses.
For a Request graph, the result records the Response.
The host reads the executing role's grants before each node.
