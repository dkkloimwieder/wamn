import { createEffect, createMemo, createSignal, For, Show, untrack } from "solid-js";
import {
  SidebarContextSwitcher,
  SidebarGroup,
  type SidebarContext,
  type DashboardShellProps,
} from "@wfe/components/layout";
import { FieldError } from "@wfe/components/fields";
import { envRoutes, member, type ControlMineResult, type EnvListResultEnvs } from "./control-client";
import type { Transport } from "@wamn/web-runtime";
import { envSegment, type Address } from "./address";
import { NavigationLink } from "./page";
import { projectPages } from "./projects";
import { createLoad } from "./records";
import type { ScreenProps, ShellRoute } from "./shell";
import { userPages } from "./users";
import { value } from "./outcome";

type Navigation = Parameters<NonNullable<DashboardShellProps["navigation"]>>[0];

export function ControlNavigation(props: {
  org: string;
  aud: string;
  mine: Pick<ControlMineResult, "org_admin" | "projects">;
  holds: ScreenProps["holds"];
  params: Readonly<Record<string, string | undefined>>;
  address: Address;
  transport: Transport;
  navigation: Navigation;
}) {
  const root = () => `/${props.aud}`;
  const href = (route: ShellRoute, params = props.params) =>
    `${root()}/${route.path.replace(/:(\w+)/g, (_, name: string) =>
      name === "env" ? envSegment(params[name]!) : encodeURIComponent(params[name]!),
    )}`;
  const path = () => props.address.url().pathname;
  const project = () => (path().startsWith(`${href(projectPages.list)}/`) ? props.params.project : undefined);
  const env = () => (project() ? props.params.env : undefined);
  const principal = () => (path().startsWith(`${href(userPages.list)}/`) ? props.params.principal : undefined);
  const projectPath = (name = project()) => href(projectPages.detail, { project: name });
  const envPath = (name = env()) => href(projectPages.environment, { project: project(), env: name });
  const projects = createMemo(() =>
    props.mine.projects.filter((entry) => props.holds(member.list.route.operation, entry.project)),
  );
  const [envs, setEnvs] = createSignal<readonly EnvListResultEnvs[]>([]);
  const { trouble, setTrouble, run } = createLoad();
  const [projectsOpen, setProjectsOpen] = createSignal(true);
  const [envsOpen, setEnvsOpen] = createSignal(true);
  const [usersOpen, setUsersOpen] = createSignal(true);
  const projectNames = () => [
    ...new Set([...projects().map((entry) => entry.project), ...(project() ? [project()!] : [])]),
  ];
  const envNames = () => [
    ...new Set([...envs().map((entry) => entry.name), ...(env() ? [env()!] : [])]),
  ];
  const expanded = (open: boolean) => open && !props.navigation.compact();
  const projectsActive = () => path() === href(projectPages.list) || path() === href(projectPages.create);
  const withinRoute = (href: string) => path() === href || path().startsWith(`${href}/`);
  createEffect(project, (name) => {
    setEnvs([]);
    setTrouble(undefined);
    if (!name || !untrack(() => props.holds(envRoutes.list.route.operation, name))) return;
    return run(async (current) => {
      const result = await envRoutes.list(props.transport, [{ project: name }]);
      if (current()) setEnvs(value(result).envs);
    });
  });
  const org = (): SidebarContext => ({ id: root(), kind: "Organization", name: props.org });
  const currentProject = (): SidebarContext => ({ id: projectPath(), kind: "Project", name: project()! });
  const current = (): SidebarContext =>
    env()
      ? { id: envPath(), kind: "Environment", name: `${project()}/${env()}` }
      : project()
        ? currentProject()
        : org();
  const choices = (): SidebarContext[] =>
    env()
      ? envs().map((entry) => ({
          id: envPath(entry.name),
          kind: "Environment",
          name: `${project()}/${entry.name}`,
        }))
      : project()
        ? projects()
            .filter((entry) => entry.project !== project())
            .map((entry) => ({
              id: projectPath(entry.project),
              kind: "Project",
              name: entry.project,
            }))
        : [];
  const navigate = (href: string) => {
    props.address.navigate(href);
    props.navigation.close();
  };
  function Link(link: { href: string; label: string; close?: () => void; active?: boolean }) {
    return (
      <NavigationLink
        as="a"
        href={link.href}
        data-ui-text="system"
        title={link.label}
        aria-current={(link.active ?? path() === link.href) ? "page" : undefined}
        navigate={(href) => {
          navigate(href);
          link.close?.();
        }}
      >
        {link.label}
      </NavigationLink>
    );
  }
  return (
    <div class="ui-dashboard-menu">
      <SidebarContextSwitcher
        value={current()}
        options={choices()}
        parent={env() ? currentProject() : project() ? org() : undefined}
        compact={props.navigation.compact()}
        onValueChange={(context) => navigate(context.id)}
      />
      <Show when={trouble()}>{(message) => <FieldError role="alert">{message()}</FieldError>}</Show>
      <Show when={!project()}>
        <Link href={root()} label="Control home" />
      </Show>
      <Show when={!env()}>
        <SidebarGroup
          label={projectPages.list.label}
          compact={props.navigation.compact()}
          open={projectsOpen()}
          onOpenChange={setProjectsOpen}
          onExpand={() => setProjectsOpen(true)}
          active={projectsActive() || (path() === projectPath() && !expanded(projectsOpen()))}
        >
          {(close) => (
            <>
              <Link href={href(projectPages.list)} label="All projects" close={close} active={false} />
              <For each={projectNames()}>
                {(name) => (
                  <Link
                    href={projectPath(name)}
                    label={name}
                    close={close}
                    active={expanded(projectsOpen()) && path() === projectPath(name)}
                  />
                )}
              </For>
            </>
          )}
        </SidebarGroup>
      </Show>
      <Show when={!project()}>
        <Show when={props.holds(userPages.list.operation)}>
          <Show
            when={principal()}
            fallback={
              <Link
                href={href(userPages.list)}
                label={userPages.list.label}
                active={path() === href(userPages.list) || path() === href(userPages.invite)}
              />
            }
          >
            <SidebarGroup
              label={userPages.list.label}
              compact={props.navigation.compact()}
              open={usersOpen()}
              onOpenChange={setUsersOpen}
              onExpand={() => setUsersOpen(true)}
              active={path() === href(userPages.detail) || !expanded(usersOpen())}
            >
              {(close) => (
                <>
                  <Link href={href(userPages.list)} label="All users" close={close} />
                  <For each={[userPages.projects, userPages.memberships]}>
                    {(route) => (
                      <Link
                        href={href(route)}
                        label={route.label}
                        close={close}
                        active={expanded(usersOpen()) && withinRoute(href(route))}
                      />
                    )}
                  </For>
                </>
              )}
            </SidebarGroup>
          </Show>
        </Show>
      </Show>
      <Show when={project()}>
        <SidebarGroup
          label={projectPages.environments.label}
          compact={props.navigation.compact()}
          open={envsOpen()}
          onOpenChange={setEnvsOpen}
          onExpand={() => setEnvsOpen(true)}
          active={path() === href(projectPages.environments) || (path() === envPath() && !expanded(envsOpen()))}
        >
          {(close) => (
            <>
              <Link href={href(projectPages.environments)} label="All environments" close={close} active={false} />
              <For each={envNames()}>
                {(name) => (
                  <Link
                    href={envPath(name)}
                    label={name}
                    close={close}
                    active={expanded(envsOpen()) && path() === envPath(name)}
                  />
                )}
              </For>
            </>
          )}
        </SidebarGroup>
      </Show>
      <Show when={project() && !env()}>
        <Link
          href={href(projectPages.members)}
          label={projectPages.members.label}
          active={withinRoute(href(projectPages.members))}
        />
      </Show>
      <Show when={env()}>
        <For each={[projectPages.workloads, projectPages.liveReleases, projectPages.environmentMembers]}>
          {(route) => <Link href={href(route)} label={route.label} active={withinRoute(href(route))} />}
        </For>
      </Show>
    </div>
  );
}
