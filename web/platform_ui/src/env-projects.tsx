import { createMemo, createSignal, onCleanup, Show, untrack } from "solid-js";
import { AlertDialog } from "@wfe/components";
import { Button, FieldError, Input } from "@wfe/components/fields";
import { DashboardPanel } from "@wfe/components/layout";
import { createForm, type FormRowErrors } from "@wfe/form";
import { FormView, type FormDescription } from "@wfe/generator";
import { envRoutes, project, projectEnv, type EnvironmentDocument } from "./control-client";
import { JobStatus } from "./job-status";
import { errorMessage, value } from "./outcome";
import { createLoad, Records } from "./records";
import type { ScreenProps } from "./shell";

type EnvProject = EnvironmentDocument["projects"][number];
type Client = NonNullable<EnvProject["apps"][string]["client"]>;

function ProjectForm(props: {
  entry?: EnvProject;
  choices: readonly string[];
  onSave: (entry: EnvProject) => void;
  onCancel: () => void;
}) {
  const entry = untrack(() => props.entry);
  const defaults = {
    name: entry?.name ?? "",
    instances: entry?.database.instances,
    storage: entry?.database.storage ?? "",
    cpu: entry?.database.cpu ?? "",
    memory: entry?.database.memory ?? "",
    cadence: entry?.database.backup?.cadence ?? "",
    retention: entry?.database.backup?.retention ?? "",
    apps: Object.entries(entry?.apps ?? {}).map(([name, { client }]) => ({
      id: name,
      name,
      package: client?.package ?? "",
      web: client?.web ?? "",
    })),
  };
  const [values, setValues] = createSignal(defaults);
  const form = createForm({
    values,
    defaults: () => defaults,
    onValuesChange: setValues,
    validate: (input) => {
      if (!input.name) return { fields: { name: "Select a project." } };
      if (input.instances === undefined || !Number.isInteger(input.instances) || input.instances < 1) {
        return { fields: { instances: "Enter a positive whole number." } };
      }
      if (![input.storage, input.cpu, input.memory].every((quantity) => quantity.trim())) {
        return { form: "Enter storage, CPU, and memory." };
      }
      if (!!input.cadence.trim() !== !!input.retention.trim()) {
        return { form: "Enter both backup cadence and backup retention, or leave both blank." };
      }
      const apps = input.apps.map(({ name }) => name.trim());
      if (!apps.every(Boolean) || apps.length !== new Set(apps).size) {
        return { form: "Enter a different name for each application." };
      }
      const rows: Record<string, FormRowErrors<Client>> = Object.create(null);
      for (const app of input.apps) {
        const clientPackage = app.package.trim();
        const web = app.web.trim();
        const fields: Partial<Record<keyof Client, string>> = {};
        if (web && !clientPackage) fields.package = "Enter a client package.";
        if (clientPackage && !web) fields.web = "Enter a client release digest.";
        if (web && !/^sha256:[0-9a-f]{64}$/.test(web)) {
          fields.web = "Enter sha256: followed by 64 lowercase hexadecimal characters.";
        }
        if (fields.package || fields.web) rows[app.id] = { fields };
      }
      return { rows: { apps: rows } };
    },
    onSubmit: async (input) => {
      const cadence = input.cadence.trim();
      const apps = Object.fromEntries(input.apps.map((app) => {
        const name = app.name.trim();
        const clientPackage = app.package.trim();
        const web = app.web.trim();
        const selection = entry && Object.hasOwn(entry.apps, app.id) ? { ...entry.apps[app.id] } : {};
        if (clientPackage && web) selection.client = { package: clientPackage, web };
        else delete selection.client;
        return [name, selection];
      }));
      props.onSave({
        ...entry,
        name: input.name,
        database: {
          instances: input.instances!,
          storage: input.storage.trim(),
          ...(entry?.database.storage_class ? { storage_class: entry.database.storage_class } : {}),
          cpu: input.cpu.trim(),
          memory: input.memory.trim(),
          ...(cadence ? { backup: { cadence, retention: input.retention.trim() } } : {}),
        },
        apps,
      });
      return { ok: true };
    },
  });
  return (
    <FormView
      description={{
        id: "environment-project",
        title: entry ? `Edit ${entry.name}` : "Add project",
        fields: [
          { field: "name", label: "Project", control: "select" },
          { field: "instances", label: "Instances", control: "number", empty: "undefined" },
          { field: "storage", label: "Storage", control: "text" },
          { field: "cpu", label: "CPU", control: "text" },
          { field: "memory", label: "Memory", control: "text" },
          { field: "cadence", label: "Backup cadence", control: "text" },
          { field: "retention", label: "Backup retention", control: "text" },
          {
            field: "apps", label: "Applications", control: "repeat",
            fields: [
              { field: "name", label: "Application name", control: "text" },
              { field: "package", label: "Client package", control: "text" },
              { field: "web", label: "Client release digest", control: "text" },
            ],
          },
        ],
        submit: { id: "save", label: "Save project" },
        actions: [{ id: "cancel", label: "Cancel", variant: "ghost" }],
      } as const satisfies FormDescription<typeof defaults>}
      messages={{ addRow: "Add application", removeRow: "Remove application" }}
      bindings={{
        form,
        choices: { name: () => props.choices.map((name) => ({ value: name, label: name })) },
        disabled: (field) => field === "name" && !!entry,
        repeated: { apps: {
          rowKey: (row) => row.id,
          createRow: () => ({ id: crypto.randomUUID(), name: "", package: "", web: "" }),
        } },
        actions: { cancel: { run: props.onCancel } },
      }}
    />
  );
}

export function EnvironmentProjects(props: {
  transport: ScreenProps["transport"];
  env: string;
  onMissing: (missing: boolean) => void;
  onChanged: () => void;
}) {
  const { active, trouble, setTrouble, run } = createLoad();
  const controller = new AbortController();
  onCleanup(() => controller.abort());
  const options = { signal: controller.signal };
  const [document, setDocument] = createSignal<EnvironmentDocument>();
  const [changes, setChanges] = createSignal<ReadonlyMap<string, EnvProject>>(new Map());
  const [editor, setEditor] = createSignal<{ entry?: EnvProject; choices: readonly string[] }>();
  const [busy, setBusy] = createSignal(false);
  const [needsReload, setNeedsReload] = createSignal(false);
  const [confirmation, setConfirmation] = createSignal<string>();
  const [typedName, setTypedName] = createSignal("");
  const [job, setJob] = createSignal<{ id: string; project: string; afterSuccess: () => Promise<void> }>();
  const installed = (name: string) => document()?.projects.some((entry) => entry.name === name);
  const projects = createMemo(() => {
    const saved = document()?.projects ?? [];
    const draft = changes();
    const names = new Set(saved.map((entry) => entry.name));
    return [
      ...saved.map((entry) => draft.get(entry.name) ?? entry),
      ...[...draft.values()].filter((entry) => !names.has(entry.name)),
    ];
  });
  let read = 0;
  const refresh = async () => {
    const request = ++read;
    const result = await envRoutes.document(props.transport, [{ env: props.env }], options);
    if (!active() || request !== read) return;
    props.onMissing(result.status === "refused" && result.code === "env_not_found");
    setDocument(value(result));
    setNeedsReload(false);
    setTrouble(undefined);
  };
  run(refresh);

  const add = async () => {
    setBusy(true);
    setTrouble(undefined);
    try {
      const list = value(await project.list(props.transport, [{}], options)).projects;
      if (!active()) return;
      const choices = list.filter((entry) => entry.active && !projects().some(({ name }) => name === entry.name))
        .map((entry) => entry.name);
      if (choices.length) setEditor({ choices });
      else setTrouble("There are no other active projects to add.");
    } catch (error) {
      if (active()) setTrouble(errorMessage(error));
    } finally {
      if (active()) setBusy(false);
    }
  };
  const discard = (name: string) => {
    const next = new Map(changes());
    next.delete(name);
    setChanges(next);
  };
  const start = async (name: string, submit: () => Promise<{ job: string }>, afterSuccess: () => Promise<void>) => {
    if (busy()) return;
    setBusy(true);
    setTrouble(undefined);
    setJob(undefined);
    try {
      const result = await submit();
      if (active()) setJob({ id: result.job, project: name, afterSuccess });
    } catch (error) {
      if (active()) {
        setTrouble(errorMessage(error));
        setBusy(false);
      }
    }
  };
  const apply = () => {
    const saved = document();
    const draft = projects();
    const first = draft[0];
    if (needsReload() || !saved || !first) return;
    void start(first.name, async () => value(await envRoutes.configure(props.transport, [{
      project: first.name, env: props.env, app: null, document: { ...saved, projects: draft },
    }], options)), async () => {
      await refresh();
      if (active()) setChanges(new Map());
    });
  };
  const remove = (name: string, data: boolean) => {
    void start(name, async () => value(await projectEnv.deactivate(props.transport, [{
      project: name, env: props.env, data,
    }], options)), async () => {
      setNeedsReload(true);
      discard(name);
      await refresh();
    });
  };

  return (
    <DashboardPanel role="region" aria-label="Projects in this environment">
      <h2>Projects in this environment</h2>
      <Show when={trouble()}>
        {(message) => <FieldError role="alert">{message()}</FieldError>}
      </Show>
      <Show when={!document() && !trouble()}><p role="status">Loading environment document.</p></Show>
      <Show when={!document() && trouble()}>
        <Button onClick={() => run(refresh)}>Retry</Button>
      </Show>
      <Show when={document()}>
        <Records
          id="environment-projects"
          title="Projects"
          rows={projects()}
          rowKey={(entry) => entry.name}
          refresh={() => busy() ? undefined : refresh()}
          columns={[
            { id: "name", header: "Project", accessorKey: "name" },
            { id: "instances", header: "Instances", accessorFn: (entry) => entry.database.instances },
            { id: "storage", header: "Storage", accessorFn: (entry) => entry.database.storage },
            { id: "cpu", header: "CPU", accessorFn: (entry) => entry.database.cpu },
            { id: "memory", header: "Memory", accessorFn: (entry) => entry.database.memory },
            { id: "cadence", header: "Backup cadence", accessorFn: (entry) => entry.database.backup?.cadence },
            { id: "retention", header: "Backup retention", accessorFn: (entry) => entry.database.backup?.retention },
            { id: "apps", header: "Applications", accessorFn: (entry) => Object.keys(entry.apps).join(", ") },
            { id: "actions", header: "Actions" },
          ]}
          cells={{ actions: ({ row }) => (
            <div class="ui-form-actions">
              <Button disabled={busy() || !!editor()} onClick={() => setEditor({ entry: row, choices: [row.name] })}>
                Edit
              </Button>
              <Show when={installed(row.name)} fallback={
                <Button disabled={busy() || !!editor()} onClick={() => discard(row.name)}>Discard project</Button>
              }>
                <Button disabled={busy() || !!editor()} onClick={() => remove(row.name, false)}>
                  Remove from environment
                </Button>
                <Button disabled={busy() || !!editor()} onClick={() => {
                  setTypedName("");
                  setConfirmation(row.name);
                }}>
                  Remove and delete data
                </Button>
              </Show>
            </div>
          ) }}
        />
        <div class="ui-form-actions">
          <Button disabled={busy() || !!editor()} onClick={() => void add()}>Add project</Button>
          <Button disabled={busy() || !!editor() || needsReload() || projects().length === 0} onClick={apply}>Apply</Button>
        </div>
        <Show when={projects().length === 0}>
          <p>Add a project before applying. An environment document requires at least one project to apply.</p>
        </Show>
        <Show when={editor()} keyed>
          {(selected) => <ProjectForm
            {...selected}
            onCancel={() => setEditor(undefined)}
            onSave={(entry) => {
              setChanges(new Map(changes()).set(entry.name, entry));
              setEditor(undefined);
            }}
          />}
        </Show>
      </Show>
      <AlertDialog open={!!confirmation()} onOpenChange={(open) => { if (!open) setConfirmation(undefined); }}>
        <AlertDialog.Portal>
          <AlertDialog.Overlay />
          <AlertDialog.Content>
            <AlertDialog.Title>Remove {confirmation()} and delete its data?</AlertDialog.Title>
            <AlertDialog.Description>Type the project name to confirm permanent data deletion.</AlertDialog.Description>
            <label>
              Project name
              <Input value={typedName()} onInput={(event) => setTypedName(event.currentTarget.value)} />
            </label>
            <AlertDialog.Cancel>Cancel</AlertDialog.Cancel>
            <AlertDialog.Action disabled={typedName() !== confirmation()} onClick={() => {
              const name = confirmation();
              if (!name || typedName() !== name) return;
              setConfirmation(undefined);
              remove(name, true);
            }}>
              Delete data
            </AlertDialog.Action>
          </AlertDialog.Content>
        </AlertDialog.Portal>
      </AlertDialog>
      <Show when={job()} keyed>
        {(submitted) => <JobStatus
          transport={props.transport}
          target={{ env: props.env, project: submitted.project }}
          job={submitted.id}
          status={envRoutes.operationStatus}
          onDone={async (error, state) => {
            try {
              if (state === "succeeded") {
                await submitted.afterSuccess();
                if (active()) props.onChanged();
              } else if (error) setTrouble(error);
            } catch (failure) {
              if (active()) setTrouble(errorMessage(failure));
            } finally {
              if (active()) setBusy(false);
            }
          }}
        />}
      </Show>
    </DashboardPanel>
  );
}
