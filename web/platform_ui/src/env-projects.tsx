import { createMemo, createSignal, onCleanup, Show, untrack } from "solid-js";
import { iconEllipsis } from "@wfe/components/icons";
import { Icon, DropdownMenu, AlertDialog, FormActions, FormSection } from "@wfe/components";
import { Button, FieldError, Input } from "@wfe/components/fields";
import { DashboardPanel } from "@wfe/components/layout";
import { createForm, type FormRowErrors } from "@wfe/form";
import { FormView, type FormDescription } from "@wfe/generator";
import {
  envRoutes,
  project,
  projectEnv,
  type BackupDefaults,
  type EnvironmentDocument,
  type ProjectListResultProjects,
} from "./control-client";
import { JobStatus } from "./job-status";
import { errorMessage, value } from "./outcome";
import { createLoad, Records, StateBadge } from "./records";
import type { ScreenProps } from "./shell";

type EnvProject = EnvironmentDocument["projects"][number];
type Client = NonNullable<EnvProject["apps"][string]["client"]>;

function effectiveBackup(defaults: BackupDefaults, entry?: EnvProject): BackupDefaults {
  const backup = entry?.database.backup;
  return backup ? { ...defaults, enabled: true, ...backup } : defaults;
}

function ProjectForm(props: {
  backupDefaults: BackupDefaults;
  entry?: EnvProject;
  choices: readonly string[];
  onSave: (entry: EnvProject) => void;
  onCancel: () => void;
}) {
  const entry = untrack(() => props.entry);
  const backup = untrack(() => effectiveBackup(props.backupDefaults, entry));
  const defaults = {
    name: entry?.name ?? "",
    instances: entry?.database.instances,
    storage: entry?.database.storage ?? "",
    cpu: entry?.database.cpu ?? "",
    memory: entry?.database.memory ?? "",
    backup: backup.enabled ? "On" : "Off",
    cadence: backup.cadence,
    retention: backup.retention,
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
      const cadence = input.cadence.trim() || props.backupDefaults.cadence;
      const retention = input.retention.trim() || props.backupDefaults.retention;
      const enabled = input.backup === "On";
      const useDefault =
        !entry?.database.backup &&
        enabled === backup.enabled &&
        cadence === backup.cadence &&
        retention === backup.retention;
      const apps = Object.fromEntries(
        input.apps.map((app) => {
          const name = app.name.trim();
          const clientPackage = app.package.trim();
          const web = app.web.trim();
          const selection = entry && Object.hasOwn(entry.apps, app.id) ? { ...entry.apps[app.id] } : {};
          if (clientPackage && web) selection.client = { package: clientPackage, web };
          else delete selection.client;
          return [name, selection];
        }),
      );
      props.onSave({
        ...entry,
        name: input.name,
        database: {
          instances: input.instances!,
          storage: input.storage.trim(),
          ...(entry?.database.storage_class ? { storage_class: entry.database.storage_class } : {}),
          cpu: input.cpu.trim(),
          memory: input.memory.trim(),
          ...(useDefault ? {} : { backup: { enabled, cadence, retention } }),
        },
        apps,
      });
      return { ok: true };
    },
  });
  const title = entry ? `Edit ${entry.name}` : "Add project";
  return (
    <FormSection label={title} framed>
      <p>
        If you omit backup settings, backups are {props.backupDefaults.enabled ? "on" : "off"}. The default cadence is{" "}
        <code>{props.backupDefaults.cadence}</code> and the default retention is {props.backupDefaults.retention}.
      </p>
      <FormView
        aria-label={title}
        description={
          {
            id: "environment-project",
            layout: {
              fieldColumns: [
                ["name", "instances", "storage", "cpu"],
                ["memory", "backup", "cadence", "retention"],
              ],
            },
            fields: [
              { field: "name", label: "Project", control: "select" },
              { field: "instances", label: "Instances", control: "number", empty: "undefined" },
              { field: "storage", label: "Storage", control: "text" },
              { field: "cpu", label: "CPU", control: "text" },
              { field: "memory", label: "Memory", control: "text" },
              { field: "backup", label: "Backups", control: "select" },
              { field: "cadence", label: "Backup cadence", control: "text" },
              { field: "retention", label: "Backup retention", control: "text" },
              {
                field: "apps",
                label: "Applications",
                control: "repeat",
                fields: [
                  { field: "name", label: "Application name", control: "text" },
                  { field: "package", label: "Client package", control: "text" },
                  { field: "web", label: "Client release digest", control: "text" },
                ],
              },
            ],
            submit: { id: "save", label: "Save project" },
            actions: [{ id: "cancel", label: "Cancel", variant: "ghost" }],
          } as const satisfies FormDescription<typeof defaults>
        }
        messages={{ addRow: "Add application", removeRow: "Remove application" }}
        bindings={{
          form,
          choices: {
            name: () => props.choices.map((name) => ({ value: name, label: name })),
            backup: () => ["On", "Off"].map((value) => ({ value, label: value })),
          },
          disabled: (field) => field === "name" && !!entry,
          repeated: {
            apps: {
              rowKey: (row) => row.id,
              createRow: () => ({ id: crypto.randomUUID(), name: "", package: "", web: "" }),
            },
          },
          actions: { cancel: { run: props.onCancel } },
        }}
      />
    </FormSection>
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
  const [backupDefaults, setBackupDefaults] = createSignal<BackupDefaults>();
  const [activeNames, setActiveNames] = createSignal<ReadonlySet<string>>(new Set());
  const [changes, setChanges] = createSignal<ReadonlyMap<string, EnvProject>>(new Map());
  const [editor, setEditor] = createSignal<{ entry?: EnvProject; choices: readonly string[] }>();
  const [busy, setBusy] = createSignal(false);
  const [needsReload, setNeedsReload] = createSignal(false);
  const [confirmation, setConfirmation] = createSignal<{ name: string; data: boolean }>();
  const [typedName, setTypedName] = createSignal("");
  const [job, setJob] = createSignal<{ id: string; projects: readonly string[] }>();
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
  const activeProjects = createMemo(() => projects().filter((entry) => activeNames().has(entry.name)));
  const updateActiveNames = (entries: readonly ProjectListResultProjects[]) => {
    const names = new Set(entries.filter((entry) => entry.active).map((entry) => entry.name));
    setActiveNames(names);
    return names;
  };
  let read = 0;
  let projectRead = 0;
  const refresh = async () => {
    const request = ++read;
    const listRequest = ++projectRead;
    const [result, listed, defaults] = await Promise.all([
      envRoutes.document(props.transport, [{ env: props.env }], options),
      project.list(props.transport, [{}], options),
      envRoutes.backupDefaults(props.transport, [{ env: props.env }], options),
    ]);
    if (!active() || request !== read) return;
    props.onMissing(result.status === "refused" && result.code === "env_not_found");
    const saved = value(result);
    if (listRequest === projectRead) {
      updateActiveNames(value(listed).projects);
      setTrouble(undefined);
    }
    setBackupDefaults(value(defaults));
    setDocument(saved);
    setNeedsReload(false);
  };
  run(refresh);

  const add = async () => {
    if (busy()) return;
    setBusy(true);
    setTrouble(undefined);
    const listRequest = ++projectRead;
    try {
      const listed = await project.list(props.transport, [{}], options);
      if (!active() || listRequest !== projectRead) return;
      const names = updateActiveNames(value(listed).projects);
      const choices = [...names].filter((name) => !projects().some((entry) => entry.name === name));
      if (choices.length) setEditor({ choices });
      else setTrouble("There are no other active projects to add.");
    } catch (error) {
      if (active()) setTrouble(errorMessage(error));
    } finally {
      if (active()) setBusy(false);
    }
  };
  const discard = (names: readonly string[]) => {
    const next = new Map(changes());
    for (const name of names) next.delete(name);
    setChanges(next);
  };
  const start = async (names: readonly string[], submit: () => Promise<{ job: string }>) => {
    if (busy()) return;
    setBusy(true);
    setTrouble(undefined);
    setJob(undefined);
    try {
      const result = await submit();
      if (active()) setJob({ id: result.job, projects: names });
    } catch (error) {
      if (active()) {
        setTrouble(errorMessage(error));
        setBusy(false);
      }
    }
  };
  const apply = () => {
    const saved = document();
    const draft = activeProjects();
    const first = draft[0];
    if (needsReload() || !saved || !first) return;
    void start(
      draft.map((entry) => entry.name),
      async () =>
        value(
          await envRoutes.configure(
            props.transport,
            [
              {
                project: first.name,
                env: props.env,
                app: null,
                document: { ...saved, projects: draft },
              },
            ],
            options,
          ),
        ),
    );
  };
  const remove = (name: string, data: boolean) => {
    void start(
      [name],
      async () =>
        value(
          await projectEnv.deactivate(
            props.transport,
            [
              {
                project: name,
                env: props.env,
                data,
              },
            ],
            options,
          ),
        ),
    );
  };

  return (
    <DashboardPanel role="region" title="Projects in this environment">
      <Show when={trouble()}>{(message) => <FieldError role="alert">{message()}</FieldError>}</Show>
      <Show when={!document() && !trouble()}>
        <p role="status">Loading environment document.</p>
      </Show>
      <Show when={!document() && trouble()}>
        <Button onClick={() => run(refresh)}>Retry</Button>
      </Show>
      <Show when={document()}>
        <Records
          alignment={{ instances: "right" }}
          embedded
          create={{ label: "Add project", run: add, disabled: busy() || !!editor() }}
          title="Projects"
          rows={projects()}
          rowKey={(entry) => entry.name}
          refresh={() => (busy() ? undefined : refresh())}
          columns={[
            { id: "name", size: 125, header: "Project", accessorKey: "name" },
            { id: "state", size: 125, header: "Project state" },
            { id: "instances", size: 85, header: "Instances", accessorFn: (entry) => entry.database.instances },
            { id: "storage", size: 85, header: "Storage", accessorFn: (entry) => entry.database.storage },
            { id: "cpu", size: 60, header: "CPU", accessorFn: (entry) => entry.database.cpu },
            { id: "memory", size: 80, header: "Memory", accessorFn: (entry) => entry.database.memory },
            {
              id: "backup",
              size: 85,
              header: "Backups",
              accessorFn: (entry) => (effectiveBackup(backupDefaults()!, entry).enabled ? "On" : "Off"),
            },
            {
              id: "cadence",
              size: 130,
              header: "Backup cadence",
              accessorFn: (entry) => effectiveBackup(backupDefaults()!, entry).cadence,
            },
            {
              id: "retention",
              size: 130,
              header: "Backup retention",
              accessorFn: (entry) => effectiveBackup(backupDefaults()!, entry).retention,
            },
            {
              id: "apps",
              size: 135,
              header: "Applications",
              accessorFn: (entry) => Object.keys(entry.apps).join(", "),
            },
            { id: "actions", size: 64, header: "Actions" },
          ]}
          cells={{
            state: (cell) => <StateBadge value={activeNames().has(cell.row.name) ? "active" : "inactive"} />,
            actions: (cell) => (
              <DropdownMenu>
                <DropdownMenu.Trigger
                  aria-label={`Actions for ${cell.row.name}`}
                  kind="icon"
                  variant="ghost"
                  disabled={busy() || !!editor()}
                >
                  <Icon glyph={iconEllipsis} />
                </DropdownMenu.Trigger>
                <DropdownMenu.Portal>
                  <DropdownMenu.Content>
                    <DropdownMenu.Item
                      disabled={!activeNames().has(cell.row.name)}
                      onSelect={() => setEditor({ entry: cell.row, choices: [cell.row.name] })}
                    >
                      Edit
                    </DropdownMenu.Item>
                    <Show
                      when={installed(cell.row.name)}
                      fallback={
                        <DropdownMenu.Item onSelect={() => discard([cell.row.name])}>Discard project</DropdownMenu.Item>
                      }
                    >
                      <DropdownMenu.Item onSelect={() => setConfirmation({ name: cell.row.name, data: false })}>
                        Remove from environment
                      </DropdownMenu.Item>
                      <DropdownMenu.Item
                        onSelect={() => {
                          setTypedName("");
                          setConfirmation({ name: cell.row.name, data: true });
                        }}
                      >
                        Remove and delete data
                      </DropdownMenu.Item>
                    </Show>
                  </DropdownMenu.Content>
                </DropdownMenu.Portal>
              </DropdownMenu>
            ),
          }}
        />
        <FormActions align="start">
          <Button disabled={busy() || !!editor() || needsReload() || activeProjects().length === 0} onClick={apply}>
            Apply
          </Button>
        </FormActions>
        <Show when={projects().length === 0}>
          <p>Add a project before applying. An environment document requires at least one project to apply.</p>
        </Show>
        <Show when={projects().length > 0 && activeProjects().length === 0}>
          <p>Apply requires an active project. Activate a project or add an active project.</p>
        </Show>
        <Show when={editor()} keyed>
          {(selected) => (
            <ProjectForm
              {...selected}
              backupDefaults={backupDefaults()!}
              onCancel={() => setEditor(undefined)}
              onSave={(entry) => {
                setChanges(new Map(changes()).set(entry.name, entry));
                setEditor(undefined);
              }}
            />
          )}
        </Show>
      </Show>
      <AlertDialog
        open={!!confirmation()}
        onOpenChange={(open) => {
          if (!open) setConfirmation(undefined);
        }}
      >
        <AlertDialog.Portal>
          <AlertDialog.Overlay />
          <AlertDialog.Content>
            <Show when={confirmation()} keyed>
              {(action) => (
                <>
                  <AlertDialog.Title>
                    Remove {action.name} {action.data ? "and delete its data" : "from environment"}?
                  </AlertDialog.Title>
                  <AlertDialog.Description>
                    {action.data
                      ? "Type the project name to confirm permanent data deletion."
                      : "The project will stop running in this environment. Its data will stay."}
                  </AlertDialog.Description>
                  <Show when={action.data}>
                    <label>
                      Project name
                      <Input value={typedName()} onInput={(event) => setTypedName(event.currentTarget.value)} />
                    </label>
                  </Show>
                  <AlertDialog.Cancel>Cancel</AlertDialog.Cancel>
                  <AlertDialog.Action
                    disabled={action.data && typedName() !== action.name}
                    onClick={() => {
                      if (action.data && typedName() !== action.name) return;
                      setConfirmation(undefined);
                      remove(action.name, action.data);
                    }}
                  >
                    {action.data ? "Delete data" : "Remove from environment"}
                  </AlertDialog.Action>
                </>
              )}
            </Show>
          </AlertDialog.Content>
        </AlertDialog.Portal>
      </AlertDialog>
      <Show when={job()} keyed>
        {(submitted) => (
          <JobStatus
            transport={props.transport}
            target={{ env: props.env, project: submitted.projects[0]! }}
            job={submitted.id}
            status={envRoutes.operationStatus}
            onDone={async (error, state) => {
              try {
                if (state === "succeeded") {
                  setNeedsReload(true);
                  discard(submitted.projects);
                  await refresh();
                  if (active()) props.onChanged();
                } else if (error) setTrouble(error);
              } catch (failure) {
                if (active()) setTrouble(errorMessage(failure));
              } finally {
                if (active()) setBusy(false);
              }
            }}
          />
        )}
      </Show>
    </DashboardPanel>
  );
}
