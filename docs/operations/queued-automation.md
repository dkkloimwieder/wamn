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
For Data change, enable creates the pull consumer before it enables the workflow. Disable removes it after the database commits.
Disable the current Data change version before enabling another Data change version.

## Upgrade Data change workflows

1. Before the platform rollout, pause writes and [let pending deliveries finish](#let-pending-deliveries-finish) if you cannot skip changes. Record and disable every enabled Data change workflow in every app of the affected environments.
2. Install the new platform with `wamn platform deploy`. Do not deploy an app until step 4 is complete. A host from before the refresh refuses the new app release, and the app does not start.
3. Make sure that every NATS member is up. Then run `wamn platform rollout`, which refreshes each environment. Refresh creates the `TOPIC_` stream of each active project and renews the NATS logins, so that hosts can publish topic messages. If a member is down, refresh stops and names it. Run the rollout again after the member returns.
4. Wait for environment refresh to finish and make sure that all readers and host pods run the new version. Refresh updates active readers before hosts. An old reader ignores transaction metadata with `app`, so those events have no user and depth zero. An old host ends delivery of an event with `app`.
5. Build and publish each package with a handler again. `event-input` has the new field `device` and is now in the WIT package `wamn:event@0.2.0`. In each handler, take the type from `wamn:event/event@0.2.0`. If a handler was built with another version, deploy names the package and the handler and changes nothing. A rollback to an app release does not make this check, so do not roll back to a release from before the upgrade while the new host runs.
6. Redeploy every app with the new platform bundle. The application chart supplies the workflow service, which must match the host version. An app that you do not redeploy does not start on the new host, so plan for downtime until its redeploy.
7. After the first deploy with a handler, make sure that [its consumer exists](#find-event-consumers). A new consumer starts at new messages, so JetStream does not deliver earlier messages to the handler.
8. Enable the workflows you disabled, then resume writes. This creates new consumers with one exact [subject](../architecture/platform-services.md#events) filter per operation, including the package and model.

The consumer starts with new messages. The host skips changes committed before the log position recorded at enable.
If a stored version has a condition, move the check to the first node after entry and save a new version without the condition before enabling it.
A run admitted before the upgrade from a version with a condition fails during recovery.
The workflow input is the whole event. Use `op` for the operation.

Upgrade the edge devices of the project only after these steps. See the [upgrade of an edge](edge.md#upgrade).
An inactive project gets its `TOPIC_` stream at the next environment apply or activation.

Before a platform rollback, stop each edge device that publishes topic messages. An old host ends the delivery of each message that names a device.
Calls to an upgraded edge device fail with 400 `invalid-header` until you upgrade the platform again.
For a platform rollback, disable Data change workflows again and restore the app releases that ran on the old host. Their workflow service matches that host.
An old host cannot read a `wamn.app` with topic names or base packages. A host from before handlers also cannot read one with Data change handlers. Rolling back the platform leaves retained events and topic messages unchanged.
Wait until the old readers and hosts are in place before enabling workflows, so the new consumers skip retained events with `app`.

Events without `app` still work with the new host. A message in an incompatible older format ends delivery like any permanent refusal.
The host logs one error with the subject and message ID. Storage faults count toward the [delivery limit](../architecture/platform-services.md#data-change-delivery).

## Find event consumers

You need `kubectl` access to the `platform` namespace and `jq`.
Set the org, environment and project. The command reads the consumers of both project streams from the NATS monitor.

```bash
(
  set -o pipefail
  org='<org>' env='<env>' project='<project>'
  name="${#org}_${org}_${#env}_${env}_${#project}_${project}"
  for member in wamn-nats-0 wamn-nats-1 wamn-nats-2; do
    kubectl -n platform exec "$member" -c nats -- \
      wget -q -T 5 -O- 'http://127.0.0.1:8222/jsz?accounts=true&streams=true&consumers=true&config=true&limit=-1' |
      jq -r --arg member "$member" --arg name "$name" '
        .account_details[]?.stream_detail[]? | select(.name == "EVT_" + $name or .name == "TOPIC_" + $name) |
        .consumer_detail[]? | select(.cluster.leader == $member) |
        [.name, (.config.filter_subject // (.config.filter_subjects | join(","))),
         .created, "pending=\(.num_pending)", "unacknowledged=\(.num_ack_pending)"] | @tsv' ||
      printf '%s did not answer\n' "$member" >&2
  done
)
```

Each line gives the consumer name, its subject filter, its creation time and two counts.
`pending` counts messages that JetStream has yet to deliver. `unacknowledged` counts delivered messages that have yet to finish, including messages that wait for a retry.
The command reads each consumer from its leader, because the other members can report zero pending messages.
If a member does not answer, the command names it and reads the other members. The consumers that it led are missing until JetStream moves them to a new leader. Wait a few seconds and run the command again until every known consumer appears.

The name of a handler consumer starts with `handler_`. The name of a workflow consumer starts with `workflow_`.
For each topic of the handler, find a `handler_` line with the matching filter:

- A Data change topic has the filter `evt.<org>.<env>.<project>.<package>.<model>.<op>`.
- A topic name has the filter `topic.<org>.<env>.<project>.*.<package>.<topic>`. The `*` after the project selects every app and every edge device.

The filter keeps the wildcards of the topic.
If several handlers use one topic, each handler has its own line with the same filter.
After you rename a handler, the old consumer can remain. The new consumer has the later creation time.

The workflow service requests missing consumers every 30 seconds.
If the line does not appear, search the host logs for `handler consumer unavailable`. Do not resume writes until the line appears.

## Let pending deliveries finish

1. Pause all writes, including direct SQL. Stop each edge device that publishes topic messages. Keep the applications and the reader running.
2. Set `namespace` and `cluster` as in [Recover a lost CDC slot](backup-and-recovery.md#recover-a-lost-cdc-slot). Record the current write-ahead log position in the project database.

   ```bash
   position="$(kubectl -n "$namespace" exec "${cluster}-1" -c postgres -- psql -U postgres -Atc \
     'select pg_current_wal_lsn()')"
   ```

3. Repeat this query until it prints `t`. The reader has then published every earlier change.

   ```bash
   kubectl -n "$namespace" exec "${cluster}-1" -c postgres -- psql -U postgres -Atc \
     "select confirmed_flush_lsn >= '$position' from pg_replication_slots where slot_name like 'wamn_cdc_%'"
   ```

4. Wait 30 seconds, because a host can retry a topic message for that time after its commit. Then [read the consumers](#find-event-consumers) until the output has every known consumer and each line shows `pending=0` and `unacknowledged=0`.
5. Handlers and workflows can write rows and publish topic messages that start new deliveries. Repeat steps 2 to 4 until the first read in step 4 shows only zeros.

A consumer that no running application uses keeps its counts until JetStream removes it.

## Write through SQL

Bind the user in the same transaction as the write. In a fresh psql session, enter the user's principal UUID and put the statements before `COMMIT`.

```sql
\prompt 'User principal UUID: ' principal_id
BEGIN;
SELECT set_config('wamn.principal_id', :'principal_id'::uuid::text, true),
       set_config('wamn.operation', 'admin:correct-orders', true);
-- Write the rows here.
COMMIT;
```

Replace `correct-orders` with the purpose of your write, in lowercase words joined by hyphens. See [administrative SQL](../architecture/data-access.md#actors).
Leave the app unset. The trigger supplies the user and depth zero for the transaction.
SQLSTATE `55000`, `actor-required`, means the statement had no bound user. Roll back and repeat the transaction with the user set.

## Find a failing handler

The steps are the same for Data change and topic messages.
Search the host logs of every app that runs the package. Follow the handler, subject and message ID across pods.
Each `event delivery attempt failed` warning gives the target, delivery count and reason.
If the database caused the failure, `step` names the failed step, such as `read role`, `begin and claim`, `handler statement` or `commit`.
`sqlstate` is the PostgreSQL error code. An error without a code has an `error_type` instead, such as `pool timeout` or `connection lost`.
If the handler returns an error after one of its SQL statements failed, `step` is `handler statement` and `sqlstate` or `error_type` describes the first statement that failed.
If the rollback also fails, `reason` keeps the first failure and `rollback_sqlstate` or `rollback_error_type` describes the rollback.
The log never holds the database message, row values, handler text or message body.
Look for one `ended event delivery` error when delivery stops.
A permanent refusal ends immediately. Otherwise 32 failed deliveries end the attempt to process that message, even during a long database outage.

Removing the handler package from one app leaves other apps on the same consumer.
When the last app stops pulling, the host leaves the consumer in place. JetStream removes it after seven inactive days.
This wait is intentional. It keeps the messages of a handler that a rollback brings back.
Until then, the stream also keeps the waiting messages of the consumer, within the age and size limits of the stream.
Reinstalling after removal of the consumer starts with new messages. Earlier messages are skipped.

## Find a lost topic message

Search the logs of every host pod in the environment for these errors. They never hold the message body.

- `topic message lost` gives the app, topic, message ID and cause. The host drops a message 30 seconds after the commit, or earlier if the host stops.
- `topic messages not sent because the commit outcome is unknown` gives only the message IDs. The rows can be in the database.

For a message from an edge device, search the log of the edge for `publish failed`. If the edge saves its messages, [read its status](edge.md#read-the-status-of-a-running-edge) for failed and lost ones.

The `wamn.topic` [span](observability.md#authorization-and-database-spans) of a sampled call links a message ID to its operation.
If the log has no error, [find the handler's consumer](#find-event-consumers). A message that arrived before the consumer existed is not delivered.
A full `TOPIC_` stream drops its oldest messages without a host log. See [what can be lost](../architecture/platform-services.md#what-can-be-lost).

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
