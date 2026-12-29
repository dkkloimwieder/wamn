import { createSignal, Show, untrack } from "solid-js";
import { Button, FieldError } from "@wfe/components/fields";
import { createForm } from "@wfe/form";
import { FormView, type FormDescription } from "@wfe/generator";
import {
  controlFields,
  envRoutes,
  member,
  project as projectRoutes,
  projectAdmin,
  user,
  type UserAccessResult,
} from "./control-client";
import { MissingPage, Page, RecordLink } from "./page";
import { errorMessage, schemaErrorPointer, value } from "./outcome";
import { envSegment } from "./address";
import { createLoad, type createWrite, Records } from "./records";
import type { ScreenProps } from "./shell";

export function GrantMembership(props: ScreenProps & { returnTo: string }) {
  const defaults = untrack(() => ({
    principal_id: props.params.principal ?? "",
    project: props.params.project ?? "",
    env: props.params.env ?? "",
  }));
  const [values, setValues] = createSignal(defaults);
  const [projects, setProjects] = createSignal<readonly { name: string; envs: readonly string[] }[]>([]);
  const [loaded, setLoaded] = createSignal(false);
  const [missing, setMissing] = createSignal(false);
  const { trouble, run } = createLoad();
  run(async (current) => {
    const project = defaults.project;
    let choices;
    if (project) {
      if (props.holds(projectRoutes.list.route.operation)) {
        const listed = value(await projectRoutes.list(props.transport, [{}]));
        if (!current()) return;
        const active = listed.projects.some((entry) => entry.name === project && entry.active);
        props.reportProjectActive?.(active);
        if (!active) {
          setMissing(true);
          return;
        }
      }
      const { envs } = value(await envRoutes.list(props.transport, [{ project }]));
      choices = [
        {
          name: project,
          envs: envs
            .filter((env) => props.holds(member.grant.route.operation, project, env.name))
            .map((env) => env.name),
        },
      ];
    } else {
      const outcome = await user.access(props.transport, [{ principal_id: defaults.principal_id }]);
      const result = schemaErrorPointer(outcome) === "/0/principal_id" ? undefined : value(outcome);
      if (!result?.user) {
        if (current()) setMissing(true);
        return;
      }
      if (current()) props.reportPrincipal?.(result.user);
      choices = result.projects
        .filter((entry) => entry.state === "active")
        .map((entry) => ({ name: entry.project, envs: entry.envs.map((env) => env.name) }));
    }
    if (current()) {
      setProjects(choices);
      setLoaded(true);
    }
  });
  const form = createForm({
    values,
    defaults: () => defaults,
    onValuesChange: (next) => setValues(next.project === values().project ? next : { ...next, env: "" }),
    validate: (snapshot) =>
      snapshot.principal_id.trim() && snapshot.project && snapshot.env
        ? {}
        : { form: "Enter a user ID and select a project and an environment." },
    onSubmit: async (snapshot, context) => {
      try {
        value(await member.grant(props.transport, [snapshot]));
        if (!context.signal.aborted) props.open(props.returnTo);
        return { ok: true };
      } catch (error) {
        return { ok: false, errors: { form: errorMessage(error) } };
      }
    },
  });
  return (
    <Page>
      <Show when={missing()}>
        <MissingPage />
      </Show>
      <Show when={trouble()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
      <Show when={loaded()}>
        <FormView
          description={
            {
              id: "grant-membership",
              layout: { columns: 2 },
              fields: [
                ...(!props.params.principal
                  ? [
                      {
                        field: "principal_id",
                        label: controlFields.grantMember.principal_id.title,
                        control: "text",
                      } as const,
                    ]
                  : []),
                ...(!props.params.project
                  ? [{ field: "project", label: controlFields.grantMember.project.title, control: "select" } as const]
                  : []),
                ...(!props.params.env
                  ? [{ field: "env", label: controlFields.grantMember.env.title, control: "select" } as const]
                  : []),
              ],
              submit: { id: "grant", label: "Grant membership" },
              actions: [{ id: "cancel", label: "Cancel", variant: "ghost" }],
            } as const satisfies FormDescription<typeof defaults>
          }
          bindings={{
            form,
            choices: {
              project: () => projects().map((entry) => ({ value: entry.name, label: entry.name })),
              env: () =>
                (projects().find((entry) => entry.name === form.values.project)?.envs ?? []).map((env) => ({
                  value: env,
                  label: env,
                })),
            },
            actions: { cancel: { run: () => props.open(props.returnTo) } },
          }}
        />
      </Show>
    </Page>
  );
}

type AccessRow = UserAccessResult["projects"][number]["envs"][number] & { project: string; inactive?: boolean };

export function AccessTable(
  props: ReturnType<typeof createWrite> & {
    screen: ScreenProps;
    title: string;
    orgAdmin: boolean;
    rows: AccessRow[];
    grantPath?: string;
    refresh: () => Promise<unknown>;
  },
) {
  function Action(cell: { row: AccessRow; right: "member" | "admin" }) {
    const held = () => cell.row[cell.right];
    const covered = () => {
      if (!held()) return;
      if (props.orgAdmin) return "org admin";
      if (cell.right === "member" && cell.row.admin) return "project admin";
    };
    const routes = cell.right === "member" ? member : projectAdmin;
    const command = () => (held() ? routes.revoke : routes.grant);
    const label = () => (held() ? "Revoke " : "Grant ") + (cell.right === "admin" ? "project admin" : "membership");
    return (
      <Show
        when={
          !covered() &&
          !cell.row.inactive &&
          (held() || cell.row.state === "active") &&
          props.screen.holds(command().route.operation, cell.row.project, cell.row.name)
        }
        fallback={covered() ? `Yes, from ${covered()}` : held() ? "Yes" : "No"}
      >
        <Button
          disabled={props.pending()}
          aria-label={cell.right === "member" && !held() ? `${label()} in ${cell.row.name}` : label()}
          onClick={() =>
            void props.write(() =>
              command()(props.screen.transport, [
                {
                  project: cell.row.project,
                  env: cell.row.name,
                  principal_id: props.screen.params.principal!,
                },
              ]),
            )
          }
        >
          {label()}
        </Button>
      </Show>
    );
  }
  return (
    <Records
      title={props.title}
      refresh={props.refresh}
      rows={props.rows}
      rowKey={(row) => JSON.stringify([row.project, row.name])}
      create={
        props.grantPath &&
        props.screen.holds(member.grant.route.operation, props.screen.params.project, props.screen.params.env)
          ? { label: "Grant membership", run: () => props.screen.open(props.grantPath!) }
          : undefined
      }
      formats={{ state: "badge" }}
      columns={[
        { id: "project", header: controlFields.current.projects.items.properties.project.title },
        { id: "env", header: controlFields.grantMember.env.title },
        { id: "state", header: controlFields.env.state.title, accessorKey: "state" },
        { id: "member", header: controlFields.member.envs.title, size: 200 },
        { id: "admin", header: controlFields.member.admin_envs.title, size: 220 },
      ]}
      cells={{
        project: (cell) => (
          <RecordLink screen={props.screen} path={`projects/${encodeURIComponent(cell.row.project)}`}>
            {cell.row.project}
          </RecordLink>
        ),
        env: (cell) => (
          <RecordLink
            screen={props.screen}
            path={`projects/${encodeURIComponent(cell.row.project)}/${envSegment(cell.row.name)}`}
          >
            {cell.row.name}
          </RecordLink>
        ),
        member: (cell) => <Action row={cell.row} right="member" />,
        admin: (cell) => <Action row={cell.row} right="admin" />,
      }}
    />
  );
}
