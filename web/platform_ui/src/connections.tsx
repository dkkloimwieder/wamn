import { createEffect, createSignal, Show } from "solid-js";
import { AlertDialog, ValueDisplay } from "@wfe/components";
import { Button, FieldError } from "@wfe/components/fields";
import { connectionDetailsPath, connectionsPath } from "./address";
import {
  connection,
  externalSystems,
  controlFields,
  type ConnectionDetails,
  type ConnectionEventsResult,
} from "./control-client";
import { testMessage } from "./connection-schema";
import { createRows, scope } from "./environment-records";
import { value } from "./outcome";
import { MissingPage, RecordLink, RecordPage } from "./page";
import { createLoad, Records, StateBadge } from "./records";
import type { ScreenProps } from "./shell";

const fields = controlFields.connection;
const event = controlFields.connectionEvent;

export function Connections(props: ScreenProps) {
  const list = createRows(async () =>
    value(await connection.list(props.transport, [scope(props)])).connections.filter(
      (row) => row.integration_type !== "edge",
    ),
  );
  return (
    <>
      <Show when={list.trouble()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
      <Show when={list.rows()?.length === 0}>
        <p>This project has no connections in this environment.</p>
      </Show>
      <Records
        embedded
        title="Connections"
        create={
          props.holds(connection.write.route.operation)
            ? {
                label: "Create connection",
                run: () => props.open(connectionsPath(scope(props)) + "/create"),
              }
            : undefined
        }
        rows={list.rows() ?? []}
        refresh={list.refresh}
        rowKey={(row) => row.name}
        columns={[
          { id: "name", header: fields.name.title },
          { id: "integration_type", header: fields.integration_type.title, accessorKey: "integration_type" },
          { id: "auth_type", header: fields.auth_type.title, accessorKey: "auth_type" },
          { id: "status", header: fields.status.title, accessorKey: "status" },
          { id: "refresh_status", header: fields.refresh_status.title, accessorKey: "refresh_status" },
          { id: "expires_at", header: fields.expires_at.title, accessorKey: "expires_at", size: 300 },
        ]}
        formats={{ status: "badge", expires_at: "datetime" }}
        cells={{
          name: (cell) => (
            <Show when={props.holds(connection.get.route.operation)} fallback={cell.row.name}>
              <RecordLink screen={props} path={connectionDetailsPath(scope(props), cell.row.name)}>
                {cell.row.name}
              </RecordLink>
            </Show>
          ),
        }}
      />
    </>
  );
}

function providerAddress(address: string) {
  try {
    const url = new URL(address);
    if (url.protocol === "https:" || url.protocol === "http:") return url.href;
  } catch {
    return;
  }
}

export function Connection(props: ScreenProps & { openProvider?: (url: string) => void }) {
  const request = { ...scope(props), name: props.params.connection! };
  const load = createLoad();
  const [current, setCurrent] = createSignal<ConnectionDetails | null>();
  const [pending, setPending] = createSignal(false);
  const [confirming, setConfirming] = createSignal(false);
  const [result, setResult] = createSignal<string>();
  const [system, setSystem] = createSignal<string>();
  async function refresh() {
    const response = await connection.get(props.transport, [request]);
    if (!load.active()) return;
    if (response.status === "refused" && response.code === "not_found") return setCurrent(null);
    const row = value(response);
    if (row.integration_type === "edge") return setCurrent(null);
    setCurrent(row);
    if (row.external_system_id && props.holds(externalSystems.route.operation)) {
      const systems = value(await externalSystems(props.transport, [scope(props)])).external_systems;
      if (load.active()) setSystem(systems.find((entry) => entry.id === row.external_system_id)?.name);
    }
  }
  createEffect(
    () => request,
    () => load.run(refresh),
  );
  function run(action: () => Promise<void>) {
    if (pending()) return;
    setPending(true);
    setResult(undefined);
    load.setTrouble(undefined);
    load.run(async () => {
      try {
        await action();
      } finally {
        if (load.active()) setPending(false);
      }
    });
  }
  async function test(row: ConnectionDetails) {
    const answer = value(
      await connection.test(props.transport, [
        { ...request, parameters: row.parameters, credential: null, version: null },
      ]),
    );
    if (load.active()) setResult(testMessage(answer));
  }
  async function authorize() {
    const answer = value(await connection.authorize(props.transport, [request]));
    if (!load.active()) return;
    const url = providerAddress(answer.authorization_url);
    if (!url) throw new Error("The provider returned an invalid authorization address.");
    if (props.openProvider) props.openProvider(url);
    else window.location.assign(url);
  }
  async function deactivate() {
    value(await connection.deactivate(props.transport, [request]));
    if (load.active()) {
      setCurrent(undefined);
      await refresh();
    }
  }
  return (
    <>
      <Show when={load.trouble()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
      <Show when={current() === null}>
        <MissingPage />
      </Show>
      <Show when={current()} keyed>
        {(row) => {
          const path = connectionDetailsPath(scope(props), row.name);
          const oauth = row.auth_type === "oauth2_authorization_code";
          return (
            <>
              <RecordPage
                title="Connection details"
                fields={[
                  [fields.name.title, row.name],
                  [fields.integration_type.title, row.integration_type],
                  [fields.auth_type.title, row.auth_type],
                  ["External system", row.external_system_id ? (system() ?? "Unavailable") : "None"],
                  [fields.status.title, <StateBadge value={row.status} />],
                  [fields.refresh_status.title, row.refresh_status],
                  [fields.expires_at.title, <ValueDisplay value={row.expires_at} format="datetime" />],
                  [fields.parameters.title, <pre>{JSON.stringify(row.parameters, null, 2)}</pre>],
                  ...(row.redirect_uri
                    ? [[controlFields.connectionGet.redirect_uri.title, row.redirect_uri] as const]
                    : []),
                  [
                    fields.credential_created_at.title,
                    <ValueDisplay value={row.credential_created_at} format="datetime" />,
                  ],
                  [fields.credential_created_by.title, row.credential_created_by],
                  [fields.log_level.title, row.log_level],
                  [fields.log_payload.title, String(row.log_payload)],
                  [fields.active_generation.title, row.active_generation],
                ]}
                actions={
                  <>
                    <Show when={props.holds(connection.events.route.operation)}>
                      <RecordLink screen={props} path={path + "/events"}>
                        Events
                      </RecordLink>
                    </Show>
                    <Show when={row.status === "disabled" && props.holds(connection.activate.route.operation)}>
                      <RecordLink screen={props} path={path + "/activate"}>
                        Activate
                      </RecordLink>
                    </Show>
                    <Show when={row.status === "active"}>
                      <Show when={props.holds(connection.write.route.operation)}>
                        <RecordLink screen={props} path={path + "/edit"}>
                          Edit
                        </RecordLink>
                      </Show>
                      <Show when={row.auth_type !== "none" && props.holds(connection.setCredential.route.operation)}>
                        <RecordLink screen={props} path={path + "/credential"}>
                          Replace credential
                        </RecordLink>
                      </Show>
                      <Show when={props.holds(connection.copy.route.operation)}>
                        <RecordLink screen={props} path={path + "/copy"}>
                          Copy
                        </RecordLink>
                      </Show>
                      <Show when={!oauth && props.holds(connection.test.route.operation)}>
                        <Button disabled={pending()} onClick={() => run(() => test(row))}>
                          Test
                        </Button>
                      </Show>
                      <Show when={oauth && props.holds(connection.authorize.route.operation)}>
                        <Button disabled={pending()} onClick={() => run(authorize)}>
                          Authorize
                        </Button>
                      </Show>
                      <Show when={props.holds(connection.deactivate.route.operation)}>
                        <Button disabled={pending()} onClick={() => setConfirming(true)}>
                          Deactivate
                        </Button>
                        <AlertDialog open={confirming()} onOpenChange={setConfirming}>
                          <AlertDialog.Portal>
                            <AlertDialog.Overlay />
                            <AlertDialog.Content>
                              <AlertDialog.Title>Deactivate {row.name}?</AlertDialog.Title>
                              <AlertDialog.Description>
                                New calls are refused. The stored credentials are deleted.
                              </AlertDialog.Description>
                              <AlertDialog.Cancel>Cancel</AlertDialog.Cancel>
                              <AlertDialog.Action
                                onClick={() => {
                                  setConfirming(false);
                                  run(deactivate);
                                }}
                              >
                                Deactivate
                              </AlertDialog.Action>
                            </AlertDialog.Content>
                          </AlertDialog.Portal>
                        </AlertDialog>
                      </Show>
                    </Show>
                  </>
                }
              />
              <Show when={result()}>{(text) => <p role="status">{text()}</p>}</Show>
              <Show when={row.status === "active"}>
                <p>
                  An app can use this connection only after its alias names the connection in the shared{" "}
                  <code>connections</code> map in the environment file and you run{" "}
                  <code>wamn env apply --env env.yaml</code>.
                </p>
              </Show>
            </>
          );
        }}
      </Show>
    </>
  );
}

export function ConnectionEvents(props: ScreenProps) {
  const request = { ...scope(props), name: props.params.connection! };
  const load = createLoad();
  const [page, setPage] = createSignal<ConnectionEventsResult>();
  const [pending, setPending] = createSignal(false);
  let cancel: (() => void) | undefined;
  function read(previous?: ConnectionEventsResult) {
    cancel?.();
    setPending(true);
    load.setTrouble(undefined);
    cancel = load.run(async (current) => {
      try {
        const before = previous?.next_before;
        const response = await connection.events(props.transport, [before == null ? request : { ...request, before }]);
        if (!current()) return;
        const next = value(response);
        setPage(previous ? { ...next, events: [...previous.events, ...next.events] } : next);
      } finally {
        if (current()) setPending(false);
      }
    });
  }
  const refresh = () => read();
  createEffect(() => request, refresh);
  return (
    <>
      <Show when={load.trouble()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
      {/* Reset local pagination on refresh, keeping the current page when older rows are appended. */}
      <Show when={page()?.events[0] ?? true} keyed>
        {(_first) => (
          <Records
            embedded
            title="Connection events"
            rows={page()?.events ?? []}
            refresh={refresh}
            rowKey={(row) => row.id}
            columns={[
              { id: "occurred_at", header: event.occurred_at.title, accessorKey: "occurred_at", size: 300 },
              { id: "event_type", header: event.event_type.title, accessorKey: "event_type" },
              { id: "outcome", header: event.outcome.title, accessorKey: "outcome" },
              { id: "generation", header: event.generation.title, accessorKey: "generation" },
              { id: "principal_id", header: event.principal_id.title, accessorKey: "principal_id" },
            ]}
            formats={{ occurred_at: "datetime" }}
          />
        )}
      </Show>
      <Show when={page()?.next_before != null}>
        <Button disabled={pending()} onClick={() => read(page())}>
          Load older events
        </Button>
      </Show>
    </>
  );
}
