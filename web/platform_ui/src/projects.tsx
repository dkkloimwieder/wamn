import { createEffect, createSignal, For, Show } from "solid-js";
import type { JSX } from "@solidjs/web";
import { AlertDialog } from "@wfe/components";
import { Button, FieldError } from "@wfe/components/fields";
import { FormView, type FormDescription } from "@wfe/generator";
import { StateBadge, createLoad, createServerPage, createWrite, Records } from "./records";
import { createForm } from "@wfe/form";
import {
  connection,
  control,
  controlFields,
  edgeDevice,
  envRoutes,
  member,
  permission,
  role,
  project,
  type ControlMineResult,
  type EnvListResultEnvs,
  type MemberListResultMembers,
  type ProjectListResultProjects,
} from "./control-client";
import { RecordPage, MissingPage, Page, RecordLink } from "./page";
import { AccessTable, GrantMembership } from "./membership";
import { errorMessage, value } from "./outcome";
import { outcomeMessage } from "./host-client";
import { ControlHome, EnvironmentStatus } from "./control-home";
import { EdgeDevices, EdgeDevice } from "./edge-devices";
import { ConnectionForm } from "./connection-form";
import { Connection, ConnectionEvents, Connections } from "./connections";
import { Roles, Role } from "./roles";
import { createToggleJobs, type EnvironmentJob } from "./job-status";
import { Environment } from "./env";
import { envSegment } from "./address";
import type { ScreenProps, ShellRoute, ShellSection } from "./shell";

type ProjectRow = Pick<ProjectListResultProjects, "name"> &
  Partial<Pick<ProjectListResultProjects, "active"> & Pick<ControlMineResult["projects"][number], "admin_envs">>;

function projectState(active: boolean) {
  return active ? "active" : "inactive";
}

function Projects(props: ScreenProps): JSX.Element {
  const page = createServerPage<ProjectRow>(async (input) => {
    if (!props.holds(project.list.route.operation)) {
      const mine = value(await control.mine(props.transport, [input]));
      return {
        ...mine,
        rows: mine.projects
          .filter((entry) => entry.admin_envs.length > 0)
          .map((entry) => ({ name: entry.project, admin_envs: entry.admin_envs })),
      };
    }
    const result = value(await project.list(props.transport, [input]));
    return {
      ...result,
      rows: result.projects.map((entry) => ({
        ...entry,
        admin_envs: props.controlMine?.projects.find((held) => held.project === entry.name)?.admin_envs,
      })),
    };
  });
  const refresh = () => page.refresh();
  createEffect(
    () => props.transport,
    () => {
      void refresh().catch(() => {});
    },
  );
  return (
    <>
      <Show when={props.search.created === "1"}>
        <span role="status">Project created.</span>
      </Show>
      <Records
        refresh={refresh}
        paging={page}
        alignment={{ org_admin: "center" }}
        title="Projects"
        create={
          props.holds(project.create.route.operation)
            ? { label: "Create project", run: () => props.open("create-project") }
            : undefined
        }
        rows={page.rows()}
        rowKey={(entry) => entry.name}
        columns={[
          { id: "project", header: controlFields.current.projects.items.properties.project.title },
          ...(props.holds(project.list.route.operation)
            ? [
                {
                  id: "state",
                  header: controlFields.project.active.title,
                  accessorFn: (entry: ProjectRow) =>
                    entry.active === undefined ? undefined : projectState(entry.active),
                },
              ]
            : []),
          {
            id: "admin_envs",
            header: controlFields.current.projects.items.properties.admin_envs.title,
            accessorFn: (entry) => entry.admin_envs?.join(", "),
          },
          {
            id: "org_admin",
            header: controlFields.current.org_admin.title,
            accessorFn: () => props.controlMine?.org_admin,
          },
        ]}
        formats={{ state: "badge", org_admin: "boolean-symbol" }}
        cells={{
          project: (cell) => (
            <RecordLink screen={props} path={`projects/${encodeURIComponent(cell.row.name)}`}>
              {cell.row.name}
            </RecordLink>
          ),
        }}
      />
    </>
  );
}

function CreateProject(props: ScreenProps): JSX.Element {
  const defaults = { project: "" };
  const [values, setValues] = createSignal(defaults);
  const form = createForm({
    values,
    defaults: () => defaults,
    onValuesChange: setValues,
    validate: (snapshot) => (snapshot.project.trim() ? {} : { form: "Enter a project name." }),
    onSubmit: async (snapshot, context) => {
      try {
        value(await project.create(props.transport, [snapshot]));
        if (!context.signal.aborted) props.open("projects?created=1");
        return { ok: true };
      } catch (error) {
        return { ok: false, errors: { form: errorMessage(error) } };
      }
    },
  });
  return (
    <Page>
      <FormView
        description={
          {
            id: "create-project",
            fields: [{ field: "project", label: controlFields.createProject.project.title, control: "text" }],
            submit: { id: "create-project", label: "Create project" },
            actions: [{ id: "cancel", label: "Cancel", variant: "ghost" }],
          } as const satisfies FormDescription<typeof defaults>
        }
        bindings={{ form, actions: { cancel: { run: () => props.open("projects") } } }}
      />
    </Page>
  );
}

function projectPath(project: string, env?: string): string {
  const base = `projects/${encodeURIComponent(project)}`;
  return env ? `${base}/${envSegment(env)}` : base;
}

function memberScope(project: string, env?: string) {
  return { project, ...(env ? { env } : {}) };
}

function createProjectLoad(
  props: ScreenProps,
  load: (current: () => boolean) => Promise<boolean>,
  reset?: () => void,
  loadInactive = false,
) {
  const loading = createLoad();
  const { active, setTrouble, run } = loading;
  const [state, setState] = createSignal<ReturnType<typeof projectState>>();
  const setProjectActive = (active: boolean) => {
    setState(projectState(active));
    props.reportProjectActive?.(active);
  };
  const [missing, setMissing] = createSignal(false);
  const [loaded, setLoaded] = createSignal(false);
  let generation = 0;
  const refresh = async () => {
    const request = ++generation;
    const current = () => active() && request === generation;
    setTrouble(undefined);
    if (props.holds(project.list.route.operation)) {
      const found = value(await project.list(props.transport, [{}])).projects.find(
        (entry) => entry.name === props.params.project,
      );
      if (!current()) return;
      setProjectActive(found?.active === true);
      setMissing(!found);
      if (!found) return;
      if (!found.active && !loadInactive) {
        setLoaded(true);
        return;
      }
    }
    const found = await load(current);
    if (current()) {
      setMissing(!found);
      setLoaded(found);
    }
  };
  createEffect(
    () => [props.transport, props.params.project, props.params.env, props.params.principal],
    () => {
      reset?.();
      setMissing(false);
      setLoaded(false);
      const cancel = run(refresh);
      return () => {
        cancel();
        generation++;
      };
    },
  );
  return { ...loading, refresh, state, setProjectActive, missing, loaded };
}

async function listProjectMembers(props: ScreenProps, current: () => boolean) {
  const filter = memberScope(props.params.project!, props.params.env);
  const [envs, listedMembers] = await Promise.all([
    envRoutes.list(props.transport, [{ project: filter.project }]),
    member.list(props.transport, [filter]),
  ]);
  if (
    !current() ||
    [envs, listedMembers].some((result) => result.status === "refused" && result.code === "project_not_found")
  ) {
    return;
  }
  const listed = value(envs).envs;
  if (filter.env && !listed.some((env) => env.name === filter.env)) return;
  return {
    members: value(listedMembers).members,
    envs: listed.filter(
      (entry) =>
        (!filter.env || entry.name === filter.env) &&
        props.holds(envRoutes.status.route.operation, filter.project, entry.name),
    ),
  };
}

function jobNotStarted(envelope: unknown) {
  const result: { env: string[]; completed: EnvironmentJob[] } = { env: [], completed: [] };
  if (!envelope || typeof envelope !== "object" || !("detail" in envelope)) return result;
  const { detail } = envelope;
  if (!detail || typeof detail !== "object") return result;
  if ("env" in detail && Array.isArray(detail.env)) {
    result.env = detail.env.filter((name: unknown): name is string => typeof name === "string");
  }
  if (!("completed" in detail) || !Array.isArray(detail.completed)) return result;
  result.completed = detail.completed.filter(
    (item: unknown): item is EnvironmentJob =>
      !!item &&
      typeof item === "object" &&
      "env" in item &&
      typeof item.env === "string" &&
      "job" in item &&
      typeof item.job === "string",
  );
  return result;
}

function ProjectPage(props: ScreenProps): JSX.Element {
  const [envs, setEnvs] = createSignal<readonly EnvListResultEnvs[]>([]);
  const name = () => props.params.project!;
  const [confirming, setConfirming] = createSignal(false);
  const [writeError, setWriteError] = createSignal<string>();
  const jobs = createToggleJobs(() => load.run(load.refresh));
  const load = createProjectLoad(
    props,
    async (current) => {
      const listed = await listProjectMembers(props, current);
      if (listed) setEnvs(listed.envs);
      return listed !== undefined;
    },
    () => {
      setEnvs([]);
      jobs.start([]);
      setConfirming(false);
      setWriteError(undefined);
    },
  );
  const { state, missing, trouble } = load;
  const { write, pending } = createWrite({ ...load, setTrouble: setWriteError }, load.refresh);
  const toggle = (command: typeof project.activate | typeof project.deactivate) => {
    const target = name();
    const transport = props.transport;
    void write(async () => {
      const result = await command(transport, [{ project: target }]);
      if (load.active() && name() === target) {
        if (result.status === "completed") {
          load.setProjectActive(result.value.status === "active");
          jobs.start(result.value.jobs);
        } else if (result.status === "refused" && result.code === "job_not_started") {
          const { env, completed } = jobNotStarted(result.detail);
          jobs.start(completed);
          load.run(load.refresh);
          if (env.length) {
            return { ...result, text: `${outcomeMessage(result)} Environments without a Job: ${env.join(", ")}.` };
          }
        }
      }
      return result;
    });
  };
  return (
    <Show when={!missing()} fallback={<MissingPage />}>
      <Show when={trouble()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
      <Show when={writeError()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
      <RecordPage
        title="Project details"
        fields={[
          ["Project", name()],
          [controlFields.project.active.title, <Show when={state()}>{(value) => <StateBadge value={value()} />}</Show>],
        ]}
        actions={
          <Show
            when={
              state() &&
              props.holds(state() === "active" ? project.deactivate.route.operation : project.activate.route.operation)
            }
          >
            <Button
              disabled={pending() || jobs.running()}
              onClick={() => (state() === "active" ? setConfirming(true) : toggle(project.activate))}
            >
              {state() === "active" ? "Deactivate project" : "Activate project"}
            </Button>
          </Show>
        }
      >
        <jobs.Jobs transport={props.transport} project={name()} />
      </RecordPage>
      <Show when={state() !== "inactive"}>
        <For each={envs()}>{(entry) => <EnvironmentStatus screen={props} project={name()} env={entry.name} />}</For>
      </Show>
      <AlertDialog open={confirming()} onOpenChange={setConfirming}>
        <AlertDialog.Portal>
          <AlertDialog.Overlay />
          <AlertDialog.Content>
            <AlertDialog.Title>Deactivate project {name()}?</AlertDialog.Title>
            <AlertDialog.Description>
              In every environment, the apps and the change reader for this project stop. The hosts lose access to the
              database. The database, event streams, installed releases and unfinished workflow runs stay. Select
              Activate project to start the apps and the change reader again and restore database access.
            </AlertDialog.Description>
            <AlertDialog.Cancel>Cancel</AlertDialog.Cancel>
            <AlertDialog.Action
              onClick={() => {
                setConfirming(false);
                toggle(project.deactivate);
              }}
            >
              Deactivate project
            </AlertDialog.Action>
          </AlertDialog.Content>
        </AlertDialog.Portal>
      </AlertDialog>
    </Show>
  );
}

function EnvTable(props: ScreenProps): JSX.Element {
  const defaults = { env: "" };
  const [environment, setEnvironment] = createSignal(defaults);
  const open = createForm({
    values: environment,
    defaults: () => defaults,
    onValuesChange: setEnvironment,
    validate: ({ env }) => (env.trim() ? {} : { fields: { env: "Enter an environment name." } }),
    onSubmit: async ({ env }) => {
      props.open(projectPath(props.params.project!, env.trim()));
      return { ok: true };
    },
  });
  const envPage = createServerPage<EnvListResultEnvs>(async (input) => {
    const result = value(await envRoutes.list(props.transport, [{ project: props.params.project!, ...input }]));
    return {
      ...result,
      rows: result.envs.filter((entry) =>
        props.holds(envRoutes.status.route.operation, props.params.project, entry.name),
      ),
    };
  });
  const { state, missing, trouble, refresh } = createProjectLoad(
    props,
    async () => {
      // The table shows its own page error.
      await envPage.refresh().catch(() => {});
      return true;
    },
    envPage.reset,
    true,
  );
  return (
    <Show when={!missing()} fallback={<MissingPage />}>
      <Show when={trouble()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
      <Show when={state() === "active" && props.holds(envRoutes.document.route.operation)}>
        <Page>
          <FormView
            description={{
              id: "open-environment",
              fields: [{ field: "env", label: "Environment name", control: "text" }],
              submit: { id: "open", label: "Open environment" },
            }}
            bindings={{ form: open }}
          />
        </Page>
      </Show>
      <Records
        refresh={refresh}
        paging={envPage}
        formats={{ state: "badge" }}
        title="Environments"
        rows={envPage.rows()}
        rowKey={(env) => env.name}
        columns={[
          { id: "env", header: controlFields.grantMember.env.title },
          { id: "state", header: controlFields.env.state.title, accessorKey: "state" },
        ]}
        cells={{
          env: (cell) => (
            <Show when={state() !== "inactive"} fallback={cell.row.name}>
              <RecordLink screen={props} path={projectPath(props.params.project!, cell.row.name)}>
                {cell.row.name}
              </RecordLink>
            </Show>
          ),
        }}
      />
    </Show>
  );
}

function MemberTable(props: ScreenProps): JSX.Element {
  const base = () => projectPath(props.params.project!, props.params.env);
  const memberPage = createServerPage<MemberListResultMembers>(async (input) => {
    const result = value(
      await member.list(props.transport, [{ ...memberScope(props.params.project!, props.params.env), ...input }]),
    );
    return { ...result, rows: result.members };
  });
  const { state, missing, trouble, refresh } = createProjectLoad(
    props,
    async (current) => {
      if (props.params.env) {
        const listed = value(await envRoutes.list(props.transport, [{ project: props.params.project! }])).envs;
        if (!current() || !listed.some((env) => env.name === props.params.env)) return false;
      }
      // The table shows its own page error.
      await memberPage.refresh().catch(() => {});
      return true;
    },
    memberPage.reset,
  );
  return (
    <Show when={!missing()} fallback={<MissingPage />}>
      <Show when={trouble()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
      <Show when={state() !== "inactive"}>
        <Records
          refresh={refresh}
          paging={memberPage}
          alignment={{ org_admin: "center" }}
          title="Members"
          rows={memberPage.rows()}
          rowKey={(entry) => entry.principal_id}
          create={
            props.holds(member.grant.route.operation)
              ? { label: "Grant membership", run: () => props.open(`${base()}/members/grant`) }
              : undefined
          }
          columns={[
            {
              id: "display_name",
              header: controlFields.member.display_name.title,
              accessorKey: "display_name",
              size: 180,
            },
            { id: "email", header: controlFields.member.email.title, accessorKey: "email", size: 250 },
            {
              id: "principal_id",
              header: controlFields.member.principal_id.title,
              accessorKey: "principal_id",
              size: 120,
            },
            { id: "org_admin", header: controlFields.member.org_admin.title, accessorKey: "org_admin", size: 100 },
            {
              id: "admin_envs",
              header: controlFields.member.admin_envs.title,
              accessorFn: (entry) => entry.admin_envs.length,
              size: 120,
            },
            {
              id: "memberships",
              header: controlFields.member.envs.title,
              accessorFn: (entry) => entry.envs.length,
            },
          ]}
          formats={{ principal_id: "short-hash", org_admin: "boolean-symbol" }}
          cells={{
            display_name: (cell) => (
              <RecordLink screen={props} path={`${base()}/members/${encodeURIComponent(cell.row.principal_id)}`}>
                {cell.row.display_name}
              </RecordLink>
            ),
          }}
        />
      </Show>
    </Show>
  );
}

function MemberPage(props: ScreenProps): JSX.Element {
  const name = () => props.params.project!;
  const [envs, setEnvs] = createSignal<EnvListResultEnvs[]>([]);
  const base = () => projectPath(name(), props.params.env);
  const [members, setMembers] = createSignal<readonly MemberListResultMembers[]>([]);
  const load = createProjectLoad(props, async (current) => {
    const listed = await listProjectMembers(props, current);
    if (!current() || !listed) return false;
    setMembers(listed.members);
    setEnvs(listed.envs);
    return true;
  });
  const { active, state, missing, loaded, trouble, refresh } = load;
  const selectedMember = () =>
    state() === "inactive" ? undefined : members().find((entry) => entry.principal_id === props.params.principal);
  createEffect(selectedMember, (record) => {
    if (record) props.reportPrincipal?.(record);
  });
  const { write, pending } = createWrite(load, async () => {
    await refresh();
    if (active() && !missing() && !selectedMember()) props.open(`${base()}/members`);
  });
  return (
    <Show when={!missing() && !(loaded() && !selectedMember())} fallback={<MissingPage />}>
      <Show when={trouble()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
      <Show when={selectedMember()}>
        {(current) => (
          <>
            <RecordPage
              title="Member details"
              fields={[
                [controlFields.member.email.title, current().email],
                [controlFields.member.principal_id.title, current().principal_id],
                ["Project", name()],
              ]}
            />
            <AccessTable
              orgAdmin={current().org_admin}
              screen={props}
              refresh={refresh}
              pending={pending}
              write={write}
              title={`Memberships for ${current().email}`}
              grantPath={`${base()}/members/${encodeURIComponent(current().principal_id)}/grant`}
              rows={envs().map(({ name: env, state }) => ({
                project: name(),
                name: env,
                state,
                member: current().envs.includes(env),
                admin: current().admin_envs.includes(env),
              }))}
            />
          </>
        )}
      </Show>
    </Show>
  );
}

export const projectPages = {
  list: {
    path: "projects",
    label: "Projects",
    operation: control.mine.route.operation,
    component: Projects,
    scroll: "content",
  },
  create: {
    path: "create-project",
    label: "Create project",
    operation: project.create.route.operation,
    component: CreateProject,
  },
  detail: {
    path: "projects/:project",
    operation: member.list.route.operation,
    component: ProjectPage,
  },
  environments: {
    path: "projects/:project/envs",
    label: "Environments",
    operation: envRoutes.list.route.operation,
    component: EnvTable,
    scroll: "content",
  },
  members: {
    path: "projects/:project/members",
    label: "Members",
    operation: member.list.route.operation,
    component: MemberTable,
    scroll: "content",
  },
  environment: {
    path: "projects/:project/:env",
    operation: envRoutes.status.route.operation,
    component: Environment,
  },
  workloads: {
    path: "projects/:project/:env/workloads",
    label: "Workloads",
    operation: envRoutes.status.route.operation,
    component: (props) => <Environment {...props} table="workloads" />,
    scroll: "content",
  },
  liveReleases: {
    path: "projects/:project/:env/live-releases",
    label: "Live releases",
    operation: envRoutes.status.route.operation,
    component: (props) => <Environment {...props} table="live-releases" />,
    scroll: "content",
  },
  roles: {
    path: "projects/:project/:env/roles",
    label: "Roles",
    operation: role.list.route.operation,
    component: Roles,
  },
  role: {
    path: "projects/:project/:env/roles/details/:role",
    operation: permission.list.route.operation,
    component: Role,
  },
  connections: {
    path: "projects/:project/:env/connections",
    label: "Connections",
    operation: connection.list.route.operation,
    component: Connections,
  },
  connection: {
    path: "projects/:project/:env/connections/details/:connection",
    operation: connection.get.route.operation,
    component: Connection,
  },
  connectionEvents: {
    path: "projects/:project/:env/connections/details/:connection/events",
    label: "Events",
    operation: connection.events.route.operation,
    component: ConnectionEvents,
  },
  edgeDevices: {
    path: "projects/:project/:env/edge-devices",
    label: "Edge devices",
    operation: edgeDevice.list.route.operation,
    component: EdgeDevices,
  },
  edgeDevice: {
    path: "projects/:project/:env/edge-devices/details/:device",
    operation: edgeDevice.list.route.operation,
    component: EdgeDevice,
  },
  environmentMembers: {
    path: "projects/:project/:env/members",
    label: "Members",
    operation: member.list.route.operation,
    component: MemberTable,
    scroll: "content",
  },
} satisfies Record<string, ShellRoute>;

export const controlSections: readonly ShellSection[] = [
  {
    label: projectPages.list.label,
    screens: [projectPages.list],
    routes: [
      { path: "", operation: control.mine.route.operation, component: ControlHome },
      projectPages.environments,
      projectPages.members,
      {
        path: "projects/:project/members/grant",
        label: "Grant membership",
        operation: member.grant.route.operation,
        component: (props) => (
          <GrantMembership {...props} returnTo={`projects/${encodeURIComponent(props.params.project!)}/members`} />
        ),
      },
      {
        path: "projects/:project/members/:principal/grant",
        label: "Grant membership",
        operation: member.grant.route.operation,
        component: (props) => (
          <GrantMembership
            {...props}
            returnTo={`projects/${encodeURIComponent(props.params.project!)}/members/${encodeURIComponent(props.params.principal!)}`}
          />
        ),
      },
      projectPages.create,
      {
        path: "projects/:project/members/:principal",
        operation: member.list.route.operation,
        component: MemberPage,
        scroll: "content",
      },
      projectPages.detail,
      projectPages.workloads,
      projectPages.liveReleases,
      projectPages.environmentMembers,
      projectPages.roles,
      projectPages.role,
      projectPages.connections,
      projectPages.connection,
      {
        path: projectPages.connections.path + "/create",
        label: "Create connection",
        operation: connection.write.route.operation,
        component: (props) => <ConnectionForm {...props} mode="create" />,
      },
      {
        path: projectPages.connection.path + "/edit",
        label: "Edit connection",
        operation: connection.write.route.operation,
        component: (props) => <ConnectionForm {...props} mode="edit" />,
      },
      {
        path: projectPages.connection.path + "/credential",
        label: "Replace credential",
        operation: connection.setCredential.route.operation,
        component: (props) => <ConnectionForm {...props} mode="credential" />,
      },
      {
        path: projectPages.connection.path + "/activate",
        label: "Activate connection",
        operation: connection.activate.route.operation,
        component: (props) => <ConnectionForm {...props} mode="activate" />,
      },
      {
        path: projectPages.connection.path + "/copy",
        label: "Copy parameters",
        operation: connection.copy.route.operation,
        component: (props) => <ConnectionForm {...props} mode="copy" />,
      },
      projectPages.connectionEvents,
      projectPages.edgeDevices,
      projectPages.edgeDevice,
      {
        path: "projects/:project/:env/members/grant",
        label: "Grant membership",
        operation: member.grant.route.operation,
        component: (props) => (
          <GrantMembership
            {...props}
            returnTo={`projects/${encodeURIComponent(props.params.project!)}/${envSegment(props.params.env!)}/members`}
          />
        ),
      },
      {
        path: "projects/:project/:env/members/:principal/grant",
        label: "Grant membership",
        operation: member.grant.route.operation,
        component: (props) => (
          <GrantMembership
            {...props}
            returnTo={`projects/${encodeURIComponent(props.params.project!)}/${envSegment(props.params.env!)}/members/${encodeURIComponent(props.params.principal!)}`}
          />
        ),
      },
      {
        path: "projects/:project/:env/members/:principal",
        operation: member.list.route.operation,
        component: MemberPage,
        scroll: "content",
      },
      projectPages.environment,
    ],
  },
];
