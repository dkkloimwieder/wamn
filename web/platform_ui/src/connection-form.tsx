import { createEffect, createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import {
  CheckboxField,
  Field,
  FormActions,
  FormGrid,
  FormSection,
  HelpText,
  Input,
  Label,
  NativeSelect,
  Textarea,
  Button,
  FieldError,
} from "@wfe/components";
import { createForm } from "@wfe/form";
import { connectionsPath, connectionDetailsPath } from "./address";
import {
  connection,
  externalSystems,
  integrationTypes,
  type ConnectionDetails,
  type IntegrationType,
  type ExternalSystem,
} from "./control-client";
import { scope } from "./environment-records";
import { collect, connectionError, fields, object, testMessage, type Fields, type Values } from "./connection-schema";
import { googleKey } from "./google-key";
import { errorMessage, value } from "./outcome";
import { MissingPage, Page, RecordLink } from "./page";
import { createLoad } from "./records";
import type { ScreenProps } from "./shell";
import { CopyParameters } from "./connection-copy";

type Mode = "create" | "edit" | "credential" | "activate" | "copy";
type Data = { row?: ConnectionDetails; types: readonly IntegrationType[]; systems: readonly ExternalSystem[] };
const levels = ["trace", "debug", "info", "warn", "error", "critical"].map((code) => ({ code, title: code }));
const newest = (type: IntegrationType) => type.versions.at(-1)?.parameter_schema;
function title(type: IntegrationType) {
  const label = object(newest(type)).title;
  return typeof label === "string" ? label : type.code;
}

export function ConnectionForm(props: ScreenProps & { mode: Mode }) {
  const load = createLoad();
  const [data, setData] = createSignal<Data | null>();
  const [busy, setBusy] = createSignal(false);
  const target = scope(props);
  const name = props.params.connection;
  const back = name ? connectionDetailsPath(target, name) : connectionsPath(target);
  const write = props.mode === "create" || props.mode === "edit";
  const requiredState = props.mode === "activate" ? "disabled" : "active";
  function unavailable(row?: ConnectionDetails) {
    if (!row) return;
    if (row.status !== requiredState) return `This action requires a connection with status ${requiredState}.`;
    if (props.mode === "credential" && row.auth_type === "none") return "This connection uses no credential.";
  }
  function refresh() {
    if (busy()) return;
    setBusy(true);
    load.setTrouble(undefined);
    load.run(async (active) => {
      try {
        let row: ConnectionDetails | undefined;
        if (props.mode !== "create") {
          const result = await connection.get(props.transport, [{ ...target, name: name ?? "" }]);
          if (!active()) return;
          if (result.status === "refused" && result.code === "not_found") return setData(null);
          row = value(result);
          if (row.integration_type === "edge") return setData(null);
          if (unavailable(row) || props.mode === "copy") return setData({ row, types: [], systems: [] });
        }
        const types = value(
          await integrationTypes(props.transport, [{ project: target.project }]),
        ).integration_types.filter((type) =>
          row
            ? type.code === row.integration_type
            : type.code !== "edge" && type.runtime_type === "host" && !type.local_only,
        );
        if (!active()) return;
        const systems =
          write && (!row || row.external_system_id)
            ? value(await externalSystems(props.transport, [target])).external_systems
            : [];
        if (active()) setData({ row, types, systems });
      } finally {
        if (active()) setBusy(false);
      }
    });
  }
  createEffect(() => target, refresh);
  return (
    <Page>
      <Show when={load.trouble()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
      <Show when={data() === null}>
        <MissingPage />
      </Show>
      <Show when={data()} keyed>
        {(loaded) => (
          <Show
            when={unavailable(loaded.row)}
            fallback={
              props.mode === "copy" ? (
                <CopyParameters screen={props} row={loaded.row!} back={back} />
              ) : (
                <Editor
                  screen={props}
                  data={loaded}
                  mode={props.mode}
                  write={write}
                  back={back}
                  reload={refresh}
                  loading={busy()}
                />
              )
            }
          >
            {(reason) => (
              <>
                <p role="alert">{reason()}</p>
                <RecordLink screen={props} path={back}>
                  Back to connection
                </RecordLink>
              </>
            )}
          </Show>
        )}
      </Show>
    </Page>
  );
}

function FieldLabel(props: { text: string; required: boolean }) {
  return (
    <div>
      <Label>{props.text}</Label>
      <Show when={props.required}>
        <span aria-hidden="true"> *</span>
      </Show>
    </div>
  );
}

function Choice(props: {
  label: string;
  selected: string;
  change: (next: string) => void;
  options: readonly { code: string; title: string }[];
  disabled?: boolean;
  optional?: boolean;
  help?: string;
}) {
  return (
    <Field required={!props.optional} disabled={props.disabled}>
      <FieldLabel text={props.label} required={!props.optional} />
      <NativeSelect value={props.selected} onValueChange={props.change}>
        <option value="">{props.optional ? "None" : "Choose…"}</option>
        <For each={props.options}>
          {(option) => (
            <option value={option.code} selected={props.selected === option.code}>
              {option.title}
            </option>
          )}
        </For>
      </NativeSelect>
      <Show when={props.help}>
        <HelpText>{props.help}</HelpText>
      </Show>
    </Field>
  );
}

function Editor(props: {
  screen: ScreenProps;
  data: Data;
  mode: Mode;
  write: boolean;
  back: string;
  reload: () => void;
  loading: boolean;
}) {
  const { row, types, systems } = props.data;
  const screen = props.screen;
  const stored = object(row?.parameters);
  const storedAuth = object(stored.auth);
  const system = systems.find((entry) => entry.id === row?.external_system_id);
  const defaults: Values = {
    name: row?.name ?? "",
    integration: row?.integration_type ?? "",
    auth: row?.auth_type ?? "",
    system: system?.name ?? "",
    level: row?.log_level ?? "warn",
    payload: String(row?.log_payload ?? true),
  };
  const [values, setValues] = createSignal<Values>(defaults);
  const integration = createMemo(() => types.find((type) => type.code === values().integration));
  const auth = createMemo(() => integration()?.auth_types.find((type) => type.code === values().auth));
  const schema = createMemo(() => {
    const type = integration();
    const login = auth();
    try {
      if (row && (!type || !login)) throw new Error("The connection type is unavailable.");
      if (login && login.code !== "none" && !login.credential_schema)
        throw new Error("The credential schema is unavailable.");
      return {
        error: undefined,
        parameters: props.write && type ? fields("parameters", newest(type) ?? null, row ? stored : undefined) : [],
        auth: props.write && login ? fields("auth", login.parameter_schema, row ? storedAuth : undefined) : [],
        credential: login?.credential_schema ? fields("credential", login.credential_schema) : [],
      };
    } catch (error) {
      return { error: errorMessage(error), parameters: [], auth: [], credential: [] };
    }
  });
  const [changed, setChanged] = createSignal(false);
  const [answer, setAnswer] = createSignal<string>();
  const [fileError, setFileError] = createSignal<string>();
  const [reading, setReading] = createSignal(false);
  let element: HTMLFormElement | undefined;
  let revision = 0;
  let testing = false;
  let submitting = false;
  function clearCredential() {
    revision++;
    setValues((old) => Object.fromEntries(Object.entries(old).filter(([key]) => !key.startsWith("credential."))));
    setFileError(undefined);
    setReading(false);
  }
  window.addEventListener("pagehide", clearCredential);
  onCleanup(() => {
    window.removeEventListener("pagehide", clearCredential);
    clearCredential();
  });
  function changeType(key: "integration" | "auth", code: string) {
    clearCredential();
    setAnswer(undefined);
    setValues((old) => {
      const next: Values = { ...old, auth: "", [key]: code };
      for (const field of Object.keys(next))
        if (field.startsWith("auth.") || (key === "integration" && field.startsWith("parameters."))) delete next[field];
      return next;
    });
  }
  async function importKey(input: HTMLInputElement) {
    const text = input.files?.[0]?.text();
    input.value = "";
    if (!text) return;
    clearCredential();
    const current = revision;
    setAnswer(undefined);
    setReading(true);
    const content = await text.catch(() => "");
    if (revision !== current) return;
    setReading(false);
    const update = googleKey(content, auth()?.code === "google_service_account", props.write ? undefined : storedAuth);
    if (!update) return setFileError("Choose a valid Google service account JSON file with an HTTPS token address.");
    if (update === "mismatch")
      return setFileError("The issuer, token address or key ID differs. Use Edit to change authentication parameters.");
    setValues((old) => ({ ...old, ...update }));
  }
  const form = createForm<Values>({
    values,
    defaults: () => defaults,
    onValuesChange: (next) => {
      setAnswer(undefined);
      setValues(next);
    },
    validate: (input) => {
      if (!input.name?.trim()) return { form: "Enter a connection name." };
      if (!integration() || !auth()) return { form: "Choose an integration type and authentication type." };
      if (!testing && props.write && row?.external_system_id && !system)
        return { form: "The stored external system could not be found. Cannot save this connection." };
      return {};
    },
    onSubmit: async (input, { signal }) => {
      const request = { ...scope(screen), name: input.name! };
      const options = { signal };
      const group = schema();
      let credential: string | null;
      let parameters: ReturnType<typeof collect>;
      try {
        const empty = group.credential.every((field) => !(input[field.id] ?? field.initial));
        credential =
          input.auth === "none" || (empty && props.mode === "edit")
            ? null
            : JSON.stringify(collect(group.credential, input));
        parameters = collect(group.parameters, input, stored);
        if (group.auth.length) parameters.auth = collect(group.auth, input, storedAuth);
      } catch (error) {
        return { ok: false, errors: { form: errorMessage(error) } };
      }
      if (testing) {
        const result = await connection.test(
          screen.transport,
          [{ ...request, parameters, credential, version: null }],
          options,
        );
        if (result.status !== "completed") return { ok: false, errors: { form: connectionError(result) } };
        if (!signal.aborted) setAnswer(testMessage(result.value));
        return { ok: true };
      }
      const result =
        props.mode === "credential"
          ? await connection.setCredential(screen.transport, [{ ...request, credential: credential! }], options)
          : props.mode === "activate"
            ? await connection.activate(screen.transport, [{ ...request, credential }], options)
            : await connection.write(
                screen.transport,
                [
                  {
                    ...request,
                    expected_generation: row?.active_generation ?? 0,
                    integration_type: input.integration!,
                    auth_type: input.auth!,
                    external_system: input.system || null,
                    authority: row?.authority ?? null,
                    parameters,
                    credential,
                    // A write of the log settings alone keeps the generation, so send only a change.
                    ...(row && input.level === row.log_level ? {} : { log_level: input.level! }),
                    ...(row && input.payload === String(row.log_payload)
                      ? {}
                      : { log_payload: input.payload === "true" }),
                  },
                ],
                options,
              );
      if (result.status !== "completed") {
        if (!signal.aborted && result.status === "refused" && result.code === "connection_changed") setChanged(true);
        return { ok: false, errors: { form: connectionError(result) } };
      }
      if (!signal.aborted) {
        clearCredential();
        screen.open(connectionDetailsPath(request, request.name));
      }
      return { ok: true };
    },
  });
  const pending = () => form.pending || reading() || props.loading;
  const problem = () =>
    schema().error ?? form.errors.form ?? (form.phase === "error" ? "The request failed." : undefined);
  createEffect(problem, (message) => {
    if (message) element?.querySelector<HTMLElement>('[role="alert"]')?.focus();
  });
  function submit(test: boolean) {
    if (submitting || pending() || schema().error) return;
    submitting = true;
    testing = test;
    setAnswer(undefined);
    void form.submit().finally(() => {
      submitting = false;
    });
  }
  function inputs(group: Fields, optional = false) {
    return (
      <For each={group}>
        {(field) => {
          const current = () => values()[field.id] ?? field.initial;
          const update = (text: string) => form.setValue(field.id, text);
          const needed = field.needsInput && !optional;
          let control: HTMLInputElement | HTMLTextAreaElement | undefined;
          function remember(node: HTMLInputElement | HTMLTextAreaElement) {
            control = node;
          }
          if (field.id.startsWith("credential."))
            onCleanup(() => {
              if (control) control.value = "";
            });
          if (field.choices.length)
            return (
              <Choice
                label={field.label}
                help={field.help}
                optional={!needed}
                disabled={field.immutable}
                selected={current()}
                change={update}
                options={field.choices.map((code) => ({ code, title: code === " " ? "Space" : code }))}
              />
            );
          return (
            <Field disabled={field.immutable} required={needed}>
              <FieldLabel text={field.label} required={needed} />
              {field.multiline ? (
                <Textarea
                  ref={remember}
                  value={current()}
                  onValueChange={update}
                  autocomplete="off"
                  spellcheck="false"
                />
              ) : (
                <Input
                  ref={remember}
                  type={field.secret ? "password" : "text"}
                  autocomplete={field.secret ? "new-password" : "off"}
                  spellcheck="false"
                  value={current()}
                  onValueChange={update}
                />
              )}
              <Show when={field.list || field.help}>
                <HelpText>
                  {field.help} {field.list ? "One per line." : ""}
                </HelpText>
              </Show>
            </Field>
          );
        }}
      </For>
    );
  }
  return (
    <form
      novalidate
      ref={(node) => {
        element = node;
      }}
      onSubmit={(event) => {
        event.preventDefault();
        submit(false);
      }}
    >
      <fieldset disabled={pending()} style={{ border: "0", padding: "0", margin: "0" }}>
        <FormGrid spacing="sections" fieldWidth={2}>
          <Show when={props.write}>
            <FormSection label="Connection" framed>
              <Field required disabled={!!row}>
                <FieldLabel text="Name" required />
                <Input value={values().name} onValueChange={(text) => form.setValue("name", text)} />
              </Field>
              <Choice
                label="Integration type"
                disabled={!!row}
                selected={values().integration!}
                change={(code) => changeType("integration", code)}
                options={types.map((type) => ({ code: type.code, title: title(type) }))}
              />
              <Choice
                label="Authentication type"
                disabled={!!row || !integration()}
                selected={values().auth!}
                change={(code) => changeType("auth", code)}
                options={integration()?.auth_types ?? []}
              />
              <Choice
                label="External system"
                optional
                disabled={!!row}
                selected={values().system!}
                change={(code) => form.setValue("system", code)}
                options={systems.map(({ name }) => ({ code: name, title: name }))}
              />
            </FormSection>
            <Show when={schema().parameters.length > 0}>
              <FormSection label="Parameters" framed>
                {inputs(schema().parameters)}
              </FormSection>
            </Show>
            <Show when={schema().auth.length > 0}>
              <FormSection label="Authentication parameters" framed>
                <Show when={props.mode === "edit" && row?.auth_type === "oauth2_authorization_code"}>
                  <p>If you change an authentication parameter, authorize the connection again.</p>
                </Show>
                {inputs(schema().auth)}
              </FormSection>
            </Show>
          </Show>
          <Show when={schema().credential.length > 0}>
            <FormSection label="Credential" framed>
              <Show when={props.mode === "edit"}>
                <p>Leave empty to keep the current credential</p>
              </Show>
              <Show when={auth()?.code === "google_service_account" || auth()?.code === "oauth2_jwt_bearer"}>
                <Field controlId="google-key">
                  <Label>Google key file</Label>
                  <input
                    type="file"
                    id="google-key"
                    accept=".json,application/json"
                    onChange={(event) => void importKey(event.currentTarget)}
                  />
                </Field>
                <Show when={fileError()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
              </Show>
              {inputs(schema().credential, props.mode === "edit")}
            </FormSection>
          </Show>
          <Show when={props.write}>
            <FormSection label="Logging" framed>
              <Choice
                label="Log level"
                selected={values().level!}
                change={(code) => form.setValue("level", code)}
                options={levels}
              />
              <CheckboxField
                label="Log payloads"
                checked={values().payload === "true"}
                onCheckedChange={(checked) => form.setValue("payload", String(checked))}
              />
            </FormSection>
          </Show>
        </FormGrid>
      </fieldset>
      <Show when={problem()}>
        {(text) => (
          <FieldError role="alert" tabindex="-1">
            {text()}
          </FieldError>
        )}
      </Show>
      <Show when={answer()}>{(text) => <p role="status">{text()}</p>}</Show>
      <FormActions>
        <Button type="submit" disabled={pending() || !!schema().error}>
          {props.mode === "create"
            ? "Create connection"
            : props.mode === "edit"
              ? "Save changes"
              : props.mode === "credential"
                ? "Replace credential"
                : "Activate connection"}
        </Button>
        <Show
          when={
            props.mode === "edit" &&
            row?.auth_type !== "oauth2_authorization_code" &&
            screen.holds(connection.test.route.operation)
          }
        >
          <Button type="button" disabled={pending() || !!schema().error} onClick={() => submit(true)}>
            Test
          </Button>
        </Show>
        <Show when={changed()}>
          <Button type="button" disabled={pending()} onClick={props.reload}>
            Load again
          </Button>
        </Show>
        <Button type="button" variant="ghost" onClick={() => screen.open(props.back)}>
          Cancel
        </Button>
      </FormActions>
    </form>
  );
}
