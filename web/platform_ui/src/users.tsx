import { createEffect, createSignal, Show } from "solid-js";
import type { JSX } from "@solidjs/web";
import { Button, FieldError, Input } from "@wfe/components/fields";
import { Icon, ValueDisplay } from "@wfe/components";
import { FormView, type CustomFieldProps, type FormDescription } from "@wfe/generator";
import { StateBadge, createLoad, createServerPage, createWrite, Records } from "./records";
import { emailError } from "./email";
import { createForm } from "@wfe/form";
import {
  controlFields,
  member,
  orgAdmin,
  projectAdmin,
  user,
  type UserAccessResult,
  type UserListResultUsers,
} from "./control-client";
import { RecordPage, MissingPage, Page, RecordLink } from "./page";
import { GrantMembership } from "./membership";
import { envSegment } from "./address";
import { outcomeMessage } from "./host-client";
import { errorMessage, schemaErrorPointer, value } from "./outcome";
import type { ScreenProps, ShellRoute, ShellSection } from "./shell";

function Users(props: ScreenProps): JSX.Element {
  const page = createServerPage<UserListResultUsers>(async (input) => {
    const result = value(await user.list(props.transport, [input]));
    return { ...result, rows: result.users };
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
      <Show when={props.search.invitation === "invited" || props.search.invitation === "enrolled"}>
        <span role="status">
          {props.search.invitation === "invited" ? "User invited." : "User is already enrolled."}
        </span>
      </Show>
      <Records
        refresh={refresh}
        paging={page}
        id="users"
        alignment={{ org_admin: "center" }}
        title="Users"
        create={
          props.holds(user.invite.route.operation)
            ? { label: "Invite user", run: () => props.open("invite-user") }
            : undefined
        }
        rows={page.rows()}
        rowKey={(selectedUser) => selectedUser.principal_id}
        columns={[
          { id: "name", header: controlFields.user.display_name.title, size: 180 },
          { id: "email", header: controlFields.user.email.title, accessorKey: "email", size: 250 },
          { id: "principal_id", header: controlFields.user.principal_id.title, accessorKey: "principal_id", size: 120 },
          { id: "state", header: controlFields.user.status.title, accessorKey: "status", size: 170 },
          { id: "org_admin", header: controlFields.user.org_admin.title, accessorKey: "org_admin", size: 120 },
        ]}
        formats={{ state: "badge", principal_id: "short-hash", org_admin: "boolean-symbol" }}
        cells={{
          name: (cell) => (
            <RecordLink screen={props} path={`users/${encodeURIComponent(cell.row.principal_id)}`}>
              {cell.row.display_name}
            </RecordLink>
          ),
        }}
      />
    </>
  );
}

function InviteUser(props: ScreenProps): JSX.Element {
  const defaults = { email: "", display_name: "" };
  const Email = (field: CustomFieldProps<typeof defaults, "email">) => <Input {...field} type="email" />;
  const [values, setValues] = createSignal(defaults);
  const form = createForm({
    values,
    defaults: () => defaults,
    onValuesChange: setValues,
    validate: (snapshot) => {
      const email = emailError(snapshot.email);
      if (email) return { fields: { email } };
      return snapshot.email.trim() && snapshot.display_name.trim()
        ? {}
        : { form: "Enter an email address and a display name." };
    },
    onSubmit: async (snapshot, context) => {
      try {
        const invited = value(
          await user.invite(props.transport, [
            {
              ...snapshot,
              memberships: [],
              project_admins: [],
              org_admin: false,
            },
          ]),
        );
        if (!context.signal.aborted) props.open(`users?invitation=${invited.invited ? "invited" : "enrolled"}`);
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
            id: "invite-user",
            layout: { fieldColumns: [["email"], ["display_name"]] },
            fields: [
              { field: "email", label: controlFields.inviteUser.email.title, control: "custom" },
              { field: "display_name", label: controlFields.inviteUser.display_name.title, control: "text" },
            ],
            submit: { id: "invite-user", label: "Invite user" },
            actions: [{ id: "cancel", label: "Cancel", variant: "ghost" }],
          } as const satisfies FormDescription<typeof defaults>
        }
        bindings={{
          form,
          fields: { email: Email },
          actions: { cancel: { run: () => props.open("users") } },
        }}
      />
    </Page>
  );
}

function userPath(principal: string): string {
  return `users/${encodeURIComponent(principal)}`;
}

function createUserLoad(props: ScreenProps) {
  const loading = createLoad();
  const { active, setTrouble, run } = loading;
  const [access, setAccess] = createSignal<UserAccessResult>();
  const [missing, setMissing] = createSignal(false);
  let generation = 0;
  const read = async (input: { limit?: number; cursor?: string } = {}) => {
    const request = ++generation;
    setTrouble(undefined);
    const project = props.params.project;
    const outcome = await user.access(props.transport, [
      { principal_id: props.params.principal!, ...(project === undefined ? {} : { project }), ...input },
    ]);
    if (!active() || request !== generation) return;
    if (outcome.status === "refused") {
      if (outcome.code === "permission-denied") {
        setAccess(undefined);
        setTrouble(outcomeMessage(outcome));
      }
      const pointer = schemaErrorPointer(outcome);
      if (pointer === "/0/principal_id" || pointer === "/0/project") {
        setAccess(undefined);
        setMissing(true);
        return;
      }
    }
    const result = value(outcome);
    if (result.user) props.reportPrincipal?.(result.user);
    setAccess(result);
    setMissing(!result.user || (project !== undefined && result.projects.length === 0));
    return result;
  };
  const watch = (refresh: () => Promise<unknown>, reset?: () => void) => {
    createEffect(
      () => [props.transport, props.params.principal, props.params.project],
      () => {
        setAccess(undefined);
        setMissing(false);
        reset?.();
        const cancel = run(refresh);
        return () => {
          cancel();
          generation++;
        };
      },
    );
  };
  return { ...loading, access, selectedUser: () => access()?.user, missing, read, watch };
}

function UserPage(props: ScreenProps): JSX.Element {
  const principalId = () => props.params.principal!;
  const load = createUserLoad(props);
  const { selectedUser, missing, trouble, watch } = load;
  const refresh = () => load.read({ limit: 1 });
  watch(refresh);
  const { pending, write } = createWrite(load, refresh);
  return (
    <Show when={!missing()} fallback={<MissingPage />}>
      <Show when={trouble()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
      <Show when={selectedUser()}>
        {(current) => (
          <RecordPage
            title="User details"
            fields={[
              [controlFields.user.email.title, current().email],
              [
                controlFields.user.principal_id.title,
                <span title={current().principal_id}>{current().principal_id}</span>,
              ],
              [controlFields.user.status.title, <StateBadge value={current().status} />],
              [
                controlFields.user.org_admin.title,
                <ValueDisplay value={current().org_admin} format="boolean-symbol" />,
              ],
            ]}
            actions={
              <>
                <Show
                  when={props.holds(
                    current().status === "active" ? user.deactivate.route.operation : user.activate.route.operation,
                  )}
                >
                  <Button
                    disabled={pending()}
                    onClick={() =>
                      void write(() =>
                        (current().status === "active" ? user.deactivate : user.activate)(props.transport, [
                          { principal_id: principalId() },
                        ]),
                      )
                    }
                  >
                    {current().status === "active" ? "Deactivate user" : "Activate user"}
                  </Button>
                </Show>
                <Show
                  when={props.holds(
                    current().org_admin ? orgAdmin.revoke.route.operation : orgAdmin.grant.route.operation,
                  )}
                >
                  <Button
                    disabled={pending()}
                    onClick={() =>
                      void write(() =>
                        (current().org_admin ? orgAdmin.revoke : orgAdmin.grant)(props.transport, [
                          { principal_id: principalId() },
                        ]),
                      )
                    }
                  >
                    {current().org_admin ? "Revoke org admin" : "Grant org admin"}
                  </Button>
                </Show>
              </>
            }
          />
        )}
      </Show>
    </Show>
  );
}

function ProjectAccessTable(props: ScreenProps): JSX.Element {
  const { selectedUser, missing, read, watch } = createUserLoad(props);
  type ProjectAccess = UserAccessResult["projects"][number];
  const projectPage = createServerPage<ProjectAccess>(async (input) => {
    const result = await read(input);
    return {
      rows: result?.projects ?? [],
      next_cursor: result?.next_cursor ?? null,
      total: result?.total ?? null,
      restarted: result?.restarted,
    };
  });
  const refresh = () => projectPage.refresh().catch(() => {});
  const projectMember = (entry: ProjectAccess) => (entry.envs.some((env) => env.member) ? selectedUser() : undefined);
  watch(refresh, projectPage.reset);
  return (
    <Show when={!missing()} fallback={<MissingPage />}>
      <Show when={!selectedUser() && projectPage.error()}>
        {(text) => <FieldError role="alert">{text()}</FieldError>}
      </Show>
      <Show when={selectedUser()}>
        <Records
          refresh={refresh}
          paging={projectPage}
          id="project-access"
          alignment={{ org_admin: "center", project_admin: "center" }}
          title="Project access"
          rows={projectPage.rows()}
          rowKey={(entry) => entry.project}
          columns={[
            {
              id: "project",
              header: controlFields.current.projects.items.properties.project.title,
              accessorKey: "project",
            },
            { id: "state", header: controlFields.env.state.title, accessorKey: "state" },
            {
              id: "display_name",
              header: controlFields.member.display_name.title,
              accessorFn: (entry) => projectMember(entry)?.display_name,
              size: 180,
            },
            {
              id: "email",
              header: controlFields.member.email.title,
              accessorFn: (entry) => projectMember(entry)?.email,
              size: 250,
            },
            {
              id: "principal_id",
              header: controlFields.member.principal_id.title,
              accessorFn: (entry) => projectMember(entry)?.principal_id,
              size: 120,
            },
            {
              id: "org_admin",
              header: controlFields.member.org_admin.title,
              accessorFn: (entry) => projectMember(entry)?.org_admin,
              size: 100,
            },
            {
              id: "project_admin",
              header: controlFields.member.project_admin.title,
              accessorKey: "project_admin",
            },
            {
              id: "memberships",
              header: controlFields.member.envs.title,
              accessorFn: (entry) => entry.envs.filter((env) => env.member).length,
            },
          ]}
          formats={{
            state: "badge",
            principal_id: "short-hash",
            org_admin: "boolean-symbol",
            project_admin: "boolean-symbol",
          }}
          cells={{
            project: (cell) => (
              <RecordLink
                screen={props}
                path={`${userPath(props.params.principal!)}/projects/${encodeURIComponent(cell.row.project)}`}
              >
                {cell.row.project}
              </RecordLink>
            ),
          }}
        />
      </Show>
    </Show>
  );
}

function MembershipTable(props: ScreenProps): JSX.Element {
  const principalId = () => props.params.principal!;
  const load = createUserLoad(props);
  const { selectedUser, missing, trouble, read: refresh, watch } = load;
  const projects = () => load.access()?.projects ?? [];
  watch(refresh);
  const { pending, write } = createWrite(load, refresh);
  const access = () => projects().find((entry) => entry.project === props.params.project);
  const membershipPath = () =>
    props.params.project
      ? `${userPath(principalId())}/projects/${encodeURIComponent(props.params.project)}`
      : `${userPath(principalId())}/memberships`;
  return (
    <Show when={!missing()} fallback={<MissingPage />}>
      <Show when={trouble()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
      <Show when={selectedUser()}>
        <RecordPage
          title="Membership details"
          fields={[
            [controlFields.user.email.title, selectedUser()!.email],
            [controlFields.user.principal_id.title, selectedUser()!.principal_id],
            ...(access()
              ? ([
                  ["Project", access()!.project],
                  [controlFields.env.state.title, <StateBadge value={access()!.state} />],
                ] as const)
              : []),
          ]}
          actions={
            <Show when={access()}>
              {(entry) => (
                <Show
                  when={
                    entry().state === "active" &&
                    props.holds(
                      entry().project_admin ? projectAdmin.revoke.route.operation : projectAdmin.grant.route.operation,
                      entry().project,
                    )
                  }
                >
                  <Button
                    disabled={pending()}
                    onClick={() =>
                      void write(() =>
                        (entry().project_admin ? projectAdmin.revoke : projectAdmin.grant)(props.transport, [
                          { project: entry().project, principal_id: principalId() },
                        ]),
                      )
                    }
                  >
                    {entry().project_admin ? "Revoke project admin" : "Grant project admin"}
                  </Button>
                </Show>
              )}
            </Show>
          }
        />
        <Records
          refresh={refresh}
          id="user-envs"
          alignment={{ revoke: "center" }}
          formats={{ state: "badge" }}
          title="Memberships"
          create={
            (props.params.project === undefined || access()?.state === "active") &&
            props.holds(member.grant.route.operation, props.params.project)
              ? { label: "Grant membership", run: () => props.open(`${membershipPath()}/grant`) }
              : undefined
          }
          rows={projects().flatMap((entry) =>
            entry.envs
              .filter((env) => env.member)
              .map(({ name, state }) => ({
                project: entry.project,
                name,
                state,
              })),
          )}
          rowKey={(env) => JSON.stringify([env.project, env.name])}
          columns={[
            { id: "project", header: controlFields.current.projects.items.properties.project.title },
            { id: "env", header: controlFields.grantMember.env.title },
            { id: "state", header: controlFields.env.state.title, accessorKey: "state" },
            { id: "revoke", header: "Action", size: 80 },
          ]}
          cells={{
            project: (cell) => (
              <RecordLink screen={props} path={`projects/${encodeURIComponent(cell.row.project)}`}>
                {cell.row.project}
              </RecordLink>
            ),
            env: (cell) => (
              <RecordLink
                screen={props}
                path={`projects/${encodeURIComponent(cell.row.project)}/${envSegment(cell.row.name)}`}
              >
                {cell.row.name}
              </RecordLink>
            ),
            revoke: (cell) => (
              <Show when={props.holds(member.revoke.route.operation, cell.row.project)}>
                <Button
                  class="ui-icon-button"
                  aria-label="Revoke membership"
                  title="Revoke membership"
                  disabled={pending()}
                  onClick={() =>
                    void write(() =>
                      member.revoke(props.transport, [
                        { project: cell.row.project, env: cell.row.name, principal_id: principalId() },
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
      </Show>
    </Show>
  );
}

export const userPages = {
  list: { path: "users", label: "Users", operation: user.list.route.operation, component: Users, scroll: "content" },
  invite: { path: "invite-user", label: "Invite user", operation: user.invite.route.operation, component: InviteUser },
  detail: { path: "users/:principal", operation: user.access.route.operation, component: UserPage },
  projects: {
    path: "users/:principal/projects",
    label: "Project access",
    operation: user.access.route.operation,
    component: ProjectAccessTable,
    scroll: "content",
  },
  memberships: {
    path: "users/:principal/memberships",
    label: "Memberships",
    operation: user.access.route.operation,
    component: MembershipTable,
    scroll: "content",
  },
} satisfies Record<string, ShellRoute>;

export const userSections: readonly ShellSection[] = [
  {
    label: userPages.list.label,
    screens: [userPages.list],
    routes: [
      userPages.invite,
      userPages.detail,
      userPages.projects,
      userPages.memberships,
      {
        path: "users/:principal/projects/:project",
        operation: user.access.route.operation,
        component: MembershipTable,
        scroll: "content",
      },
      {
        path: "users/:principal/memberships/grant",
        label: "Grant membership",
        operation: member.grant.route.operation,
        component: (props) => (
          <GrantMembership {...props} returnTo={`users/${encodeURIComponent(props.params.principal!)}/memberships`} />
        ),
      },
      {
        path: "users/:principal/projects/:project/grant",
        label: "Grant membership",
        operation: member.grant.route.operation,
        component: (props) => (
          <GrantMembership
            {...props}
            returnTo={`users/${encodeURIComponent(props.params.principal!)}/projects/${encodeURIComponent(props.params.project!)}`}
          />
        ),
      },
    ],
  },
];
