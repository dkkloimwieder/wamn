import { createSignal, Show } from "solid-js";
import { AlertDialog, FieldError } from "@wfe/components";
import { createForm } from "@wfe/form";
import { FormView } from "@wfe/generator";
import type { JsonValue } from "@wamn/web-runtime";
import { connection, envRoutes, type ConnectionDetails } from "./control-client";
import { connectionError, object } from "./connection-schema";
import { createRows, scope } from "./environment-records";
import type { OperationResult } from "./host-client";
import { value } from "./outcome";
import { RecordLink } from "./page";
import { createLoad } from "./records";
import type { ScreenProps } from "./shell";

function same(left: JsonValue | undefined, right: JsonValue | undefined): boolean {
  if (left === right) return true;
  if (!left || !right || typeof left !== "object" || typeof right !== "object") return false;
  if (Array.isArray(left))
    return (
      Array.isArray(right) && left.length === right.length && left.every((item, index) => same(item, right[index]))
    );
  if (Array.isArray(right)) return false;
  const entries = Object.entries(object(left));
  return entries.length === Object.keys(right).length && entries.every(([key, item]) => same(item, object(right)[key]));
}

export function CopyParameters(props: { screen: ScreenProps; row: ConnectionDetails; back: string }) {
  const { screen, row } = props;
  const target = scope(screen);
  const load = createLoad();
  const sources = createRows(async () => {
    const choices: { label: string; value: string }[] = [];
    let cursor: string | null = null;
    do {
      const page: OperationResult<typeof envRoutes.list> = value(
        await envRoutes.list(screen.transport, [{ project: target.project, ...(cursor ? { cursor } : {}) }]),
      );
      for (const { name } of page.envs)
        if (name !== target.env && screen.holds(connection.copy.route.operation, target.project, name))
          choices.push({ label: name, value: name });
      cursor = page.next_cursor ?? null;
    } while (cursor && load.active());
    return choices;
  });
  const [source, setSource] = createSignal("");
  const [pending, setPending] = createSignal(false);
  const [result, setResult] = createSignal<string>();
  const defaults = { env: "" };
  const [values, setValues] = createSignal(defaults);
  const form = createForm({
    values,
    defaults: () => defaults,
    onValuesChange: setValues,
    validate: ({ env }) => (env ? {} : { form: "Choose an environment." }),
    onSubmit: ({ env }) => {
      setSource(env);
      return { ok: true };
    },
  });
  function copy() {
    if (pending() || !source()) return;
    const request = { ...target, name: row.name, source_env: source() };
    setPending(true);
    load.setTrouble(undefined);
    load.run(async (active) => {
      try {
        const answer = await connection.copy(screen.transport, [request]);
        if (!active()) return;
        if (answer.status !== "completed") return load.setTrouble(connectionError(answer));
        const authorize =
          row.auth_type === "oauth2_authorization_code" &&
          !same(object(row.parameters).auth, object(answer.value.parameters).auth);
        setResult(authorize ? "Parameters copied. Authorize this connection again." : "Parameters copied.");
      } finally {
        if (active()) {
          setPending(false);
          setSource("");
        }
      }
    });
  }
  return (
    <>
      <Show when={sources.trouble() ?? load.trouble()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
      <Show
        when={result()}
        fallback={
          <Show when={sources.rows()}>
            {(choices) => (
              <Show when={choices().length} fallback={<p>No other administered environment is available.</p>}>
                <FormView
                  description={
                    {
                      id: "copy-connection",
                      fields: [{ field: "env", control: "select", label: "Source environment", required: true }],
                      submit: { id: "copy", label: "Copy parameters" },
                    } as const
                  }
                  bindings={{ form, submitDisabled: pending, disabled: pending, choices: { env: () => choices() } }}
                />
                <AlertDialog
                  open={!!source()}
                  onOpenChange={(open) => {
                    if (!open && !pending()) setSource("");
                  }}
                >
                  <AlertDialog.Portal>
                    <AlertDialog.Overlay />
                    <AlertDialog.Content>
                      <AlertDialog.Title>
                        Copy {row.name} from {source()}?
                      </AlertDialog.Title>
                      <AlertDialog.Description>
                        This replaces the current parameters and keeps the current credential.
                      </AlertDialog.Description>
                      <AlertDialog.Cancel disabled={pending()}>Cancel</AlertDialog.Cancel>
                      <AlertDialog.Action disabled={pending()} onClick={copy}>
                        Copy
                      </AlertDialog.Action>
                    </AlertDialog.Content>
                  </AlertDialog.Portal>
                </AlertDialog>
              </Show>
            )}
          </Show>
        }
      >
        {(text) => <p role="status">{text()}</p>}
      </Show>
      <RecordLink screen={screen} path={props.back}>
        Back to connection
      </RecordLink>
    </>
  );
}
