import { createSignal, For, onCleanup, Show, untrack } from "solid-js";
import type { JSX } from "@solidjs/web";
import { AlertDialog, FormActions } from "@wfe/components";
import { Button, FieldError } from "@wfe/components/fields";
import { createForm } from "@wfe/form";
import { FormView, type FormDescription } from "@wfe/generator";
import {
  appRoutes,
  controlFields,
  envRoutes,
  schema,
  type EnvListResultEnvs,
  type EnvStatusResult,
} from "./control-client";
import { EnvironmentProjects } from "./env-projects";
import { createToggleJobs, JobStatus } from "./job-status";
import { RecordPage, MissingPage } from "./page";
import { DashboardPanel } from "@wfe/components/layout";
import { EnvironmentTiles } from "./status-tiles";
import { StateBadge, createLoad, Records } from "./records";
import { errorMessage, value } from "./outcome";
import type { ScreenProps } from "./shell";

const workloadFields = controlFields.status.workloads.items.properties;
type OperationTarget = { project: string; env: string };
const operationDefaults = { app: "", release: "", revision: "" };
type OperationInput = typeof operationDefaults;

function operationActions(props: ScreenProps, target: OperationTarget, signal: AbortSignal) {
  const options = { signal };
  return {
    deploy: {
      label: "Deploy release",
      route: appRoutes.deploy.route,
      effect: "",
      send: (snapshot: OperationInput, requestId: string) =>
        appRoutes.deploy(
          props.transport,
          [{ ...target, app: snapshot.app.trim(), release: snapshot.release.trim() }],
          options,
          requestId,
        ),
    },
    stop: {
      label: "Stop application",
      route: appRoutes.stop.route,
      effect: "",
      send: (snapshot: OperationInput, requestId: string) =>
        appRoutes.stop(props.transport, [{ ...target, app: snapshot.app.trim() }], options, requestId),
    },
    rollback: {
      label: "Rollback application",
      route: appRoutes.rollback.route,
      effect: "Replace the running application code with the selected or previous release. SQL is not reversed.",
      send: (snapshot: OperationInput, requestId: string) =>
        appRoutes.rollback(
          props.transport,
          [
            {
              ...target,
              app: snapshot.app.trim(),
              revision: snapshot.revision.trim() ? Number(snapshot.revision) : null,
            },
          ],
          options,
          requestId,
        ),
    },
    diff: {
      label: "Diff schema",
      route: schema.diff.route,
      effect: "",
      send: (snapshot: OperationInput, requestId: string) =>
        schema.diff(
          props.transport,
          [{ ...target, app: snapshot.app.trim(), release: snapshot.release.trim() || null }],
          options,
          requestId,
        ),
    },
    apply: {
      label: "Apply schema",
      route: schema.apply.route,
      effect: "Apply SQL changes to this application's database tables. Changes may remove data.",
      send: (snapshot: OperationInput, requestId: string) =>
        schema.apply(
          props.transport,
          [{ ...target, app: snapshot.app.trim(), release: snapshot.release.trim() }],
          options,
          requestId,
        ),
    },
    reset: {
      label: "Reset schema",
      route: schema.reset.route,
      effect:
        "Stop all applications, clear their data, runs, queued events and authored workflows, then reapply migrations.",
      send: (_snapshot: OperationInput, requestId: string) =>
        schema.reset(props.transport, [target], options, requestId),
    },
  };
}

function OperationControls(props: ScreenProps) {
  const config = untrack(() => ({ project: props.params.project!, env: props.params.env! }));
  const controller = new AbortController();
  onCleanup(() => controller.abort());
  const actions = operationActions(props, config, controller.signal);
  const [action, setAction] = createSignal<keyof typeof actions>();
  const [job, setJob] = createSignal<string>();
  const [busy, setBusy] = createSignal(false);
  const [trouble, setTrouble] = createSignal<string>();
  const finish = (error?: string) => {
    setTrouble(error);
    setBusy(false);
  };
  return (
    <Show when={Object.values(actions).some((entry) => props.holds(entry.route.operation, config.project, config.env))}>
      <DashboardPanel role="region" aria-label="Deployment controls" title="Application and schema operations">
        <FormActions align="start">
          <For each={Object.entries(actions)}>
            {([key, entry]) => (
              <Show when={props.holds(entry.route.operation, config.project, config.env)}>
                <Button disabled={busy()} onClick={() => setAction(key as keyof typeof actions)}>
                  {entry.label}
                </Button>
              </Show>
            )}
          </For>
        </FormActions>
        <Show when={action()} keyed>
          {(selected) => {
            const entry = actions[selected];
            const defaults = operationDefaults;
            const [values, setValues] = createSignal(defaults);
            const [confirmation, setConfirmation] = createSignal<typeof defaults>();
            const needsApp = selected !== "reset";
            const needsRevision = selected === "rollback";
            const needsRelease = selected !== "stop" && selected !== "reset" && !needsRevision;
            const appField = needsApp ? controlFields[selected].app : undefined;
            const revisionField = needsRevision ? controlFields[selected].revision : undefined;
            const releaseField = needsRelease ? controlFields[selected].release : undefined;
            const requiresRelease = selected === "deploy" || selected === "apply";
            const start = async (snapshot: typeof defaults) => {
              if (
                busy() ||
                controller.signal.aborted ||
                !props.holds(entry.route.operation, config.project, config.env)
              )
                return;
              setBusy(true);
              setTrouble(undefined);
              setJob(undefined);
              setConfirmation(undefined);
              try {
                const result = value(await entry.send(snapshot, crypto.randomUUID()));
                if (!controller.signal.aborted) setJob(result.job);
              } catch (error) {
                if (!controller.signal.aborted) finish(errorMessage(error));
              }
            };
            const form = createForm({
              values,
              defaults: () => defaults,
              onValuesChange: setValues,
              validate: (snapshot) => {
                if (needsApp && !snapshot.app.trim()) return { form: "Enter an application." };
                if (requiresRelease && !snapshot.release.trim()) return { form: "Enter a release digest." };
                const revision = snapshot.revision.trim();
                if (
                  needsRevision &&
                  revision &&
                  (!/^\d+$/.test(revision) || Number(revision) < 1 || Number(revision) > 2_147_483_647)
                ) {
                  return { form: "Enter a positive revision up to 2147483647." };
                }
                return {};
              },
              onSubmit: async (snapshot) => {
                if (entry.effect) setConfirmation(snapshot);
                else await start(snapshot);
                return { ok: true };
              },
            });
            return (
              <>
                <p>
                  Project: {config.project}; environment: {config.env}
                </p>
                <FormView
                  description={
                    {
                      id: "env-operation",
                      layout: { columns: 2 },
                      title: entry.label,
                      fields: [
                        ...(appField ? [{ field: "app", label: appField.title, control: "text" } as const] : []),
                        ...(releaseField
                          ? [
                              {
                                field: "release",
                                label: requiresRelease ? releaseField.title : `${releaseField.title} (optional)`,
                                control: "text",
                              } as const,
                            ]
                          : []),
                        ...(revisionField
                          ? [
                              {
                                field: "revision",
                                label: `${revisionField.title} (optional)`,
                                control: "text",
                              } as const,
                            ]
                          : []),
                      ],
                      submit: { id: "start", label: `Start ${entry.label.toLowerCase()}` },
                    } satisfies FormDescription<typeof defaults>
                  }
                  bindings={{ form, submitDisabled: busy }}
                />
                <AlertDialog
                  open={!!confirmation()}
                  onOpenChange={(open) => {
                    if (!open) setConfirmation(undefined);
                  }}
                >
                  <AlertDialog.Portal>
                    <AlertDialog.Overlay />
                    <AlertDialog.Content>
                      <AlertDialog.Title>Confirm {entry.label.toLowerCase()}?</AlertDialog.Title>
                      <AlertDialog.Description>
                        Project: {config.project}; environment: {config.env}; application:{" "}
                        {needsApp ? confirmation()?.app : "all applications"}.
                        {needsRelease && ` Release: ${confirmation()?.release || "configured release"}. `}
                        {needsRevision && ` Revision: ${confirmation()?.revision || "previous revision"}. `}
                        {entry.effect}
                      </AlertDialog.Description>
                      <AlertDialog.Cancel>Cancel</AlertDialog.Cancel>
                      <AlertDialog.Action
                        onClick={() => {
                          const snapshot = confirmation();
                          if (snapshot) void start(snapshot);
                        }}
                      >
                        Confirm {entry.label.toLowerCase()}
                      </AlertDialog.Action>
                    </AlertDialog.Content>
                  </AlertDialog.Portal>
                </AlertDialog>
              </>
            );
          }}
        </Show>
        <Show when={trouble()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
        <Show when={job()} keyed>
          {(current) => <JobStatus transport={props.transport} target={config} job={current} onDone={finish} />}
        </Show>
      </DashboardPanel>
    </Show>
  );
}

export function Environment(
  props: ScreenProps & {
    table?: "workloads" | "live-releases";
  },
): JSX.Element {
  const config = untrack(() => ({ project: props.params.project!, env: props.params.env! }));
  const [state, setState] = createSignal<EnvListResultEnvs["state"]>();
  const [status, setStatus] = createSignal<EnvStatusResult>();
  const { active, trouble, setTrouble, run } = createLoad();
  const [missing, setMissing] = createSignal(false);
  const [documentMissing, setDocumentMissing] = createSignal(false);
  const [pending, setPending] = createSignal(false);
  const manageProjects = () => !props.table && props.holds(envRoutes.document.route.operation);
  let generation = 0;
  const jobs = createToggleJobs(() => run(refresh));
  const refresh = async () => {
    const request = ++generation;
    const [listed, observed] = await Promise.all([
      envRoutes.list(props.transport, [{ project: config.project }]),
      envRoutes.status(props.transport, [config]),
    ]);
    if (request !== generation) return;
    if (observed.status === "refused" && observed.code === "env_not_found") {
      if (active()) {
        setMissing(true);
        setState(undefined);
      }
      return;
    }
    const entry = value(listed).envs.find((entry) => entry.name === config.env);
    if (active()) {
      setMissing(!entry);
      setState(entry?.state);
    }
    if (!entry) return;
    const next = value(observed);
    if (!active()) return;
    setStatus(next);
  };
  run(refresh);
  const toggle = async () => {
    if (pending() || jobs.running() || !state()) return;
    setPending(true);
    setTrouble(undefined);
    try {
      const result = value(
        await (state() === "active" ? envRoutes.deactivate : envRoutes.activate)(props.transport, [config]),
      );
      if (!active()) return;
      jobs.start([result]);
      await refresh();
    } catch (error) {
      if (active()) setTrouble(errorMessage(error));
    } finally {
      if (active()) setPending(false);
    }
  };
  return (
    <Show when={!missing() || (manageProjects() && !documentMissing())} fallback={<MissingPage />}>
      <Show when={trouble()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
      <Show when={!props.table}>
        <RecordPage
          title="Environment details"
          fields={[
            ["Project", config.project],
            ["Environment", config.env],
            [controlFields.env.state.title, <Show when={state()}>{(value) => <StateBadge value={value()} />}</Show>],
          ]}
          actions={
            <Show
              when={
                state() &&
                props.holds(
                  state() === "active" ? envRoutes.deactivate.route.operation : envRoutes.activate.route.operation,
                )
              }
            >
              <Button disabled={pending() || jobs.running()} onClick={() => void toggle()}>
                {state() === "active" ? "Deactivate environment" : "Activate environment"}
              </Button>
            </Show>
          }
        >
          <jobs.Jobs transport={props.transport} project={config.project} />
          <Show when={!missing()}>
            <EnvironmentTiles status={status()} />
          </Show>
          <Show when={manageProjects()}>
            <EnvironmentProjects
              transport={props.transport}
              env={config.env}
              onMissing={setDocumentMissing}
              onChanged={() => run(refresh)}
            />
          </Show>
          <Show when={!missing()}>
            <OperationControls {...props} />
          </Show>
        </RecordPage>
      </Show>
      <Show when={props.table === "workloads" && status()}>
        <Records
          refresh={refresh}
          alignment={{ conditions: "right" }}
          title="Workloads"
          rows={status()?.workloads ?? []}
          rowKey={(entry) => entry.name}
          columns={[
            { id: "name", size: 340, header: workloadFields.name.title, accessorKey: "name" },
            {
              id: "conditions",
              header: workloadFields.conditions.title,
              accessorFn: (entry) => entry.conditions.length,
              size: 140,
            },
          ]}
          details={(cell) => (
            <Records
              refresh={refresh}
              formats={{ status: "badge" }}
              title={`Conditions for ${cell.row.name}`}
              rows={cell.row.conditions}
              rowKey={(entry) => entry.type}
              columns={[
                { id: "type", header: workloadFields.conditions.items.properties.type.title, accessorKey: "type" },
                {
                  id: "status",
                  header: workloadFields.conditions.items.properties.status.title,
                  accessorKey: "status",
                },
              ]}
            />
          )}
        />
      </Show>
      <Show when={props.table === "live-releases" && status()}>
        <Records
          refresh={refresh}
          alignment={{ revision: "right" }}
          title="Live releases"
          rows={status()?.workloads ?? []}
          rowKey={(entry) => entry.name}
          columns={[
            { id: "app", header: workloadFields.app.title, accessorKey: "app" },
            {
              id: "package_digest",
              header: workloadFields.package_digest.title,
              accessorKey: "package_digest",
              size: 150,
            },
            { id: "revision", size: 120, header: workloadFields.revision.title, accessorKey: "revision" },
          ]}
          cells={{
            package_digest: (cell) => (
              <span role="img" aria-label={cell.row.package_digest} title={cell.row.package_digest}>
                {cell.row.package_digest.replace(/^sha256:/, "").slice(0, 8)}
              </span>
            ),
          }}
        />
      </Show>
    </Show>
  );
}
