# Follow queries and topics from a screen

Upgrade hosts before deploying apps with `read-models` or `screen-topics`.
An older host rejects an app with either unsupported field.

Call `createUpdates` from `web/runtime` once per tab.
Give it the same API base URL as the app's transport.

## Register a query

The screen makes the initial read.
Pass the generated operation reference and a function that repeats that read with the current filters.

The [issue tracker](../../packages/apps/wamn_issue_tracker/web/src/client.ts) checks permission before following a query.
Here is the same pattern for the issue list.

```ts
import { createEffect } from "solid-js";
import { createUpdates } from "@wamn/web-runtime";

// Share this instance across screens in the tab.
const updates = createUpdates(baseUrl);

// In the issue list, return the cleanup function from the effect.
createEffect(
  () => holds("issue.list"),
  (allowed) => allowed
    ? updates.follow(operations["issue.list"].reference, page.reload)
    : undefined,
);
```

Have `reload` return a `Promise<boolean>` that resolves to `true` after the complete read succeeds.
Return `false` on failure and keep the displayed rows.
While the tab is visible, the runtime retries failed reads every 10 seconds, even when the stream follows the query.
A newer read replaces the pending retry.

Call the function returned by `follow` when the screen closes or permission changes.
One missing permission causes HTTP 403 for the whole stream, even for a query the host cannot follow.

Keep draft text and the revision the user started editing separate from the latest query result.
Keep the editor mounted during reloads and replace saved rows only when the new data arrives.
Use stable row IDs so an update leaves the user's focus and scroll position intact.

## Follow a topic

Use the [screen topic declaration](building.md#add-a-screen-topic) to follow readings from the `edge_device` package.

```kcl
"reading.live" = manifest.ScreenTopic("reading.live") {
    topics = ["edge_device.reading.captured"]
}
```

For an app package named `monitor`, grant the operation to the screen user's role.
[Sign in as an admin](deployment.md#user-roles) for the target environment.
Replace `fixture`, `env.yaml` and `viewer` with your project, environment file and role.

```bash
wamn grant-permission --project fixture --env env.yaml --role viewer --operation monitor:reading/live
wamn list-permissions --project fixture --env env.yaml --role viewer
```

Pass the generated reference to the tab's shared `updates` instance.
This screen accepts readings from the device `meter` or the app `sales`.
Omit both lists to accept every source.

```ts
const stop = updates.followTopic(operations["reading.live"].reference, {
  devices: ["meter"],
  apps: ["sales"],
  message({ body }) {
    setReading(body);
    setOld(false);
  },
  connected(online) {
    if (!online) setOld(true);
  },
});
```

Call `stop()` when the screen closes or loses permission.
Keep the old marker until a new reading arrives.
Messages sent during a disconnect, while the tab is hidden or while the runtime changes the followed set do not arrive later.
Topics have no periodic fallback read. If the screen needs the latest value, read it with a query on each connection.

## Check which queries the host can follow

Find the public read operation in the deployed `wamn.app`.
Its `read-models` array lists captured package and model pairs, including those read through base packages.
Platform tables do not count.
A change to any listed model can trigger a read.

The build knows only the SQL that the package declares.
It follows views to their base tables.
Deploy counts a history table as its logged model, even when a base package owns it.
The same capture rules apply to queries with a `changes` part.

Deploy omits `read-models` if a query reads an uncaptured application table or no captured table.
It also omits the field if the query uses its own connection or a statement or view calls a function or operator outside `pg_catalog`.
The runtime reads these queries every 10 seconds while the tab is visible.

## Check a screen that does not update

1. Bring the tab to the front.
   A hidden tab closes the stream and stops periodic reads.
   Returning to the tab starts both again and refreshes registered queries.
2. In the browser's network panel, look for `GET /<project>/<app>/api/updates`.
   The runtime replaces its single `EventSource` when queries, topics or source filters change.
   For HTTP 400, check the references and the position and spelling of each source filter.
   For HTTP 403, check every requested grant.
   For HTTP 503, check the [web stream limit](edge.md#serve-the-cluster-web-edge) and the host's connection to NATS.
3. Inspect the [events](../architecture/platform-services.md#screen-updates).
   Each `ready` triggers a read of all registered queries.
   If your query is missing from `ready`, check for reads every 10 seconds.
   After a matching `changed`, check the ordinary query request, its filters and its response.
   For a topic, check `screen-topics` in the deployed `wamn.app` and the generated reference in the request.
   Publish a matching message after `ready`. Check the `message` event against the screen's source filters.
4. While disconnected, the runtime reads all registered queries every 10 seconds.
   It retries the stream after 10 seconds and doubles the delay up to 60 seconds.
   If streams end at regular intervals, check the load balancer timeout.
