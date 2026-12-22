import { createEffect, createSignal, Show } from "solid-js";
import type { JSX } from "@solidjs/web";
import { Icon } from "@wfe/components";
import { Button, FieldError } from "@wfe/components/fields";
import { FormView, type FormDescription } from "@wfe/generator";
import { StateBadge, createLoad, createServerPage, createWrite, Records } from "./records";
import { createForm } from "@wfe/form";
import {
  control,
  controlFields,
  envRoutes,
  member,
  project,
  projectAdmin,
  type ControlMineResult,
  type EnvListResultEnvs,
  type MemberListResultMembers,
  type ProjectListResultProjects,
} from "./control-client";
import { RecordPage, MissingPage, Page, RecordLink } from "./page";
import { GrantMembership } from "./membership";
import { errorMessage, value } from "./outcome";
import { ControlHome } from "./control-home";
import { Environment } from "./env";
import { envSegment } from "./address";
import type { ScreenProps, ShellRoute, ShellSection } from "./shell";

type ProjectRow = Pick<ProjectListResultProjects, "name"> &
  Partial<Pick<ProjectListResultProjects, "active"> & Pick<ControlMineResult["projects"][number], "project_admin">>;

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
          .filter((entry) => entry.project_admin)
          .map((entry) => ({ name: entry.project, project_admin: entry.project_admin })),
      };
    }
    const result = value(await project.list(props.transport, [input]));
    return {
      ...result,
      rows: result.projects.map((entry) => ({
        ...entry,
        project_admin: props.controlMine?.projects.find((held) => held.project === entry.name)?.project_admin,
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
        id="projects"
        alignment={{ project_admin: "center", org_admin: "center" }}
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
            id: "project_admin",
            header: controlFields.current.projects.items.properties.project_admin.title,
            accessorKey: "project_admin",
          },
          {
            id: "org_admin",
            header: controlFields.current.org_admin.title,
            accessorFn: () => props.controlMine?.org_admin,
          },
        ]}
        formats={{ state: "badge", project_admin: "boolean-symbol", org_admin: "boolean-symbol" }}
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

function createProjectLoad(props: ScreenProps, load: (current: () => boolean) => Promise<boolean>, reset?: () => void) {
  const loading = createLoad();
  const { active, setTrouble, run } = loading;
  const [state, setState] = createSignal<ReturnType<typeof projectState>>();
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
      setMissing(!found);
      if (!found) return;
      setState(projectState(found.active));
      if (!found.active) {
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
  return { ...loading, refresh, state, missing, loaded };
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
  return value(listedMembers).members;
}

function ProjectPage(props: ScreenProps): JSX.Element {
  const name = () => props.params.project!;
  const load = createProjectLoad(props, async (current) => (await listProjectMembers(props, current)) !== undefined);
  const { state, missing, trouble } = load;
  const { write, pending } = createWrite(load, load.refresh);
  return (
    <Show when={!missing()} fallback={<MissingPage />}>
      <Show when={trouble()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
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
              disabled={pending()}
              onClick={() =>
                void write(() =>
                  (state() === "active" ? project.deactivate : project.activate)(props.transport, [
                    { project: name() },
                  ]),
                )
              }
            >
              {state() === "active" ? "Deactivate project" : "Activate project"}
            </Button>
          </Show>
        }
      />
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
    return { ...result, rows: result.envs };
  });
  const { state, missing, trouble, refresh } = createProjectLoad(
    props,
    async () => {
      // The table shows its own page error.
      await envPage.refresh().catch(() => {});
      return true;
    },
    envPage.reset,
  );
  return (
    <Show when={!missing()} fallback={<MissingPage />}>
      <Show when={trouble()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
      <Show when={state() !== "inactive"}>
        <>
          <Show when={props.holds(envRoutes.document.route.operation)}>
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
            id="envs"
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
                <RecordLink screen={props} path={projectPath(props.params.project!, cell.row.name)}>
                  {cell.row.name}
                </RecordLink>
              ),
            }}
          />
        </>
      </Show>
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
          id="members"
          alignment={{ org_admin: "center", project_admin: "center" }}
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
              id: "project_admin",
              header: controlFields.member.project_admin.title,
              accessorKey: "project_admin",
              size: 120,
            },
            {
              id: "memberships",
              header: controlFields.member.envs.title,
              accessorFn: (entry) => entry.envs.length,
            },
          ]}
          formats={{ principal_id: "short-hash", org_admin: "boolean-symbol", project_admin: "boolean-symbol" }}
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
  const projectBase = () => projectPath(name());
  const base = () => projectPath(name(), props.params.env);
  const [members, setMembers] = createSignal<readonly MemberListResultMembers[]>([]);
  const load = createProjectLoad(props, async (current) => {
    const listed = await listProjectMembers(props, current);
    if (!current() || !listed) return false;
    setMembers(listed);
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
                [controlFields.member.project_admin.title, current().project_admin ? "Yes" : "No"],
              ]}
              actions={
                <Show
                  when={props.holds(
                    current().project_admin ? projectAdmin.revoke.route.operation : projectAdmin.grant.route.operation,
                  )}
                >
                  <Button
                    disabled={pending()}
                    onClick={() =>
                      void write(() =>
                        (current().project_admin ? projectAdmin.revoke : projectAdmin.grant)(props.transport, [
                          { project: name(), principal_id: current().principal_id },
                        ]),
                      )
                    }
                  >
                    {current().project_admin ? "Revoke project admin" : "Grant project admin"}
                  </Button>
                </Show>
              }
            />
            <Records
              refresh={refresh}
              id="member-envs"
              alignment={{ revoke: "center" }}
              title={`Memberships for ${current().email}`}
              rows={current().envs}
              rowKey={(env) => env}
              create={
                props.holds(member.grant.route.operation)
                  ? {
                      label: "Grant membership",
                      run: () => props.open(`${base()}/members/${encodeURIComponent(current().principal_id)}/grant`),
                    }
                  : undefined
              }
              columns={[
                { id: "env", header: controlFields.grantMember.env.title },
                { id: "revoke", header: "Action", size: 80 },
              ]}
              cells={{
                env: (cell) => (
                  <RecordLink screen={props} path={`${projectBase()}/${envSegment(cell.row)}`}>
                    {cell.row}
                  </RecordLink>
                ),
                revoke: (cell) => (
                  <Show when={props.holds(member.revoke.route.operation)}>
                    <Button
                      class="ui-icon-button"
                      aria-label="Revoke membership"
                      title="Revoke membership"
                      disabled={pending()}
                      onClick={() =>
                        void write(() =>
                          member.revoke(props.transport, [
                            { project: name(), env: cell.row, principal_id: current().principal_id },
                          ]),
                        )
                      }
                    >
                      <Icon name="cross" />
                    </Button>
                  </Show>
                ),
              }}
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
