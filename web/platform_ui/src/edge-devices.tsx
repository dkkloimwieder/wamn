import { createMemo, createSignal, Show } from "solid-js";
import { AlertDialog, Badge, ValueDisplay } from "@wfe/components";
import { Button, FieldError } from "@wfe/components/fields";
import { envSegment } from "./address";
import { connectionApp, controlFields, edgeDevice, envRoutes } from "./control-client";
import { createRows, scope, SingleFieldForm, withRefusalMessage } from "./environment-records";
import { value } from "./outcome";
import { MissingPage, RecordLink, RecordPage } from "./page";
import { Records, StateBadge } from "./records";
import type { ScreenProps } from "./shell";

const fields = controlFields.edgeDevice;
const appLabel = controlFields.status.workloads.items.properties.app.title;

function createDevices(screen: ScreenProps) {
  return createRows(
    async () => value(await edgeDevice.list(screen.transport, [scope(screen)]).then(withRefusalMessage)).devices,
  );
}

function loginExpired(expiry: Date) {
  return expiry.getTime() <= Date.now();
}

function LoginExpiry(props: { expiry?: string | null }) {
  const expiry = createMemo(() => (props.expiry ? new Date(props.expiry) : undefined));
  return (
    <Show when={expiry()}>
      {(date) => (
        <>
          <ValueDisplay value={date().toISOString()} format="datetime" />{" "}
          <Show when={loginExpired(date())}>
            <Badge tone="warning">expired</Badge>
          </Show>
        </>
      )}
    </Show>
  );
}

export function EdgeDevices(props: ScreenProps) {
  const list = createDevices(props);
  const base = () =>
    `projects/${encodeURIComponent(props.params.project!)}/${envSegment(props.params.env!)}/edge-devices`;
  return (
    <>
      <Show when={list.trouble()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
      <Show when={list.rows()?.length === 0}>
        <p>This project has no edge devices in this environment.</p>
      </Show>
      <Records
        embedded
        title="Edge devices"
        rows={list.rows() ?? []}
        refresh={list.refresh}
        rowKey={(row) => row.name}
        columns={[
          { id: "name", header: fields.name.title },
          { id: "display_name", header: fields.display_name.title, accessorKey: "display_name" },
          { id: "state", header: fields.state.title, accessorKey: "state" },
          { id: "allowed_apps", header: fields.allowed_apps.title, accessorFn: (row) => row.allowed_apps.join(", ") },
          { id: "expires_at", header: fields.expires_at.title, size: 300 },
        ]}
        formats={{ state: "badge" }}
        cells={{
          name: (cell) => (
            <RecordLink screen={props} path={`${base()}/details/${encodeURIComponent(cell.row.name)}`}>
              {cell.row.name}
            </RecordLink>
          ),
          expires_at: (cell) => <LoginExpiry expiry={cell.row.expires_at} />,
        }}
      />
      <h2>Create an edge device</h2>
      <p>
        Use the file for this environment as <code>env.yaml</code>. Replace the values in angle brackets.
      </p>
      <pre>
        <code>
          {[
            `wamn edge-device create --project ${props.params.project} --env env.yaml`,
            '--name <device> --display-name "<text>" --role <role>',
            "--lifetime-seconds 86400 --allow-app <app>",
            "--output-dir <new private directory>",
          ].join(" \\\n  ")}
        </code>
      </pre>
      <p>To renew a login, run the same command with the same device name and a new output directory.</p>
    </>
  );
}

function AllowApp(props: {
  screen: ScreenProps;
  request: ReturnType<typeof scope> & { name: string };
  allowed: readonly string[];
  refresh: () => Promise<void>;
}) {
  const apps = createRows(async () => {
    const status = value(
      await envRoutes.status(props.screen.transport, [scope(props.screen)]).then(withRefusalMessage),
    );
    return [...new Set(status.workloads.map((row) => row.app))];
  });
  const choices = createMemo(() =>
    (apps.rows() ?? []).flatMap((app) => (app && !props.allowed.includes(app) ? [{ value: app, label: app }] : [])),
  );
  return (
    <>
      <Show when={apps.trouble()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
      <Show when={choices().length}>
        <SingleFieldForm
          id="allow-app"
          label={appLabel}
          submit="Allow app"
          choices={choices}
          invoke={(app) =>
            connectionApp.grant(props.screen.transport, [{ ...props.request, app }]).then(withRefusalMessage)
          }
          refresh={props.refresh}
        />
      </Show>
    </>
  );
}

export function EdgeDevice(props: ScreenProps) {
  const list = createDevices(props);
  const current = () => list.rows()?.find((row) => row.name === props.params.device);
  const [confirming, setConfirming] = createSignal(false);
  return (
    <>
      <Show when={list.trouble()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
      <Show when={list.rows() && !current()}>
        <MissingPage />
      </Show>
      <Show when={current()}>
        {(row) => {
          const request = () => ({ ...scope(props), name: row().name });
          const transport = props.transport;
          const remove = (app: string) =>
            list.write(() => connectionApp.revoke(transport, [{ ...request(), app }]).then(withRefusalMessage));
          const editable = () => row().state !== "revoked";
          const canRepeat = () => {
            const expiry = row().expires_at;
            return expiry && !loginExpired(new Date(expiry));
          };
          const revoke = () =>
            list.write(async () => {
              try {
                const result = await edgeDevice.revoke(transport, [request()]).then(withRefusalMessage);
                value(result);
                return result;
              } catch (error) {
                await list.refresh();
                throw error;
              }
            });
          return (
            <>
              <RecordPage
                title="Edge device details"
                fields={[
                  [fields.name.title, row().name],
                  [fields.display_name.title, row().display_name],
                  [fields.state.title, <StateBadge value={row().state} />],
                  [fields.expires_at.title, <LoginExpiry expiry={row().expires_at} />],
                ]}
                actions={
                  <Show
                    when={editable()}
                    fallback={
                      <Show when={canRepeat()}>
                        <Button disabled={list.pending()} onClick={() => void revoke()}>
                          Repeat revoke
                        </Button>
                        <span>
                          If the revoke reported an error, the device can still have a NATS login. Repeat the revoke.
                        </span>
                      </Show>
                    }
                  >
                    <Button disabled={list.pending()} onClick={() => setConfirming(true)}>
                      Revoke device
                    </Button>
                    <AlertDialog open={confirming()} onOpenChange={setConfirming}>
                      <AlertDialog.Portal>
                        <AlertDialog.Overlay />
                        <AlertDialog.Content>
                          <AlertDialog.Title>Revoke device {row().name}?</AlertDialog.Title>
                          <AlertDialog.Description>
                            The device loses access. This change is permanent. You cannot use this name again in this
                            project and environment. The application can accept the old token for a short time.
                          </AlertDialog.Description>
                          <AlertDialog.Cancel>Cancel</AlertDialog.Cancel>
                          <AlertDialog.Action
                            onClick={() => {
                              setConfirming(false);
                              void revoke();
                            }}
                          >
                            Revoke device
                          </AlertDialog.Action>
                        </AlertDialog.Content>
                      </AlertDialog.Portal>
                    </AlertDialog>
                  </Show>
                }
              />
              <Show when={editable()}>
                <AllowApp screen={props} request={request()} allowed={row().allowed_apps} refresh={list.refresh} />
              </Show>
              <Records
                embedded
                title={fields.allowed_apps.title}
                rows={row().allowed_apps}
                rowKey={(app) => app}
                refresh={list.refresh}
                columns={[
                  { id: "app", header: appLabel, accessorFn: (app) => app },
                  ...(editable() ? [{ id: "action", header: "Action" }] : []),
                ]}
                cells={{
                  action: (cell) => (
                    <Button disabled={list.pending()} onClick={() => void remove(cell.row)}>
                      Remove
                    </Button>
                  ),
                }}
              />
            </>
          );
        }}
      </Show>
    </>
  );
}
