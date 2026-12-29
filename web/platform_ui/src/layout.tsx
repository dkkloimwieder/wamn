import { createEffect, onCleanup, untrack, createSignal, createMemo, For, Show } from "solid-js";
import type { JSX } from "@solidjs/web";
import { Breadcrumbs } from "@wfe/components";
import { envRoutes } from "./control-client";
import { ControlNavigation } from "./control-navigation";
import type { Transport } from "@wamn/web-runtime";
import { AccountMenu } from "./appearance";
import { EntryPage, MissingPage, NavigationLink, Frame } from "./page";
import { matchPath, queryValues, type Address } from "./address";
import type { ScreenProps, ShellSection } from "./shell";

/** Load the layout only after the session and its permissions are ready. */
export default function Layout(props: {
  title: string;
  user: string;
  aud: string;
  sections: readonly ShellSection[];
  holds: ScreenProps["holds"];
  address: Address;
  controlMine?: ScreenProps["controlMine"];
  transport: Transport;
  signOut: () => Promise<void>;
  signOutError?: string;
  routes: readonly ShellSection[];
}): JSX.Element {
  const mine = untrack(() => props.controlMine);
  if (!mine)
    return (
      <EntryPage title="Org console">
        <p>You need an org or project admin role to use this console.</p>
        <Show when={props.signOutError}>{(text) => <p role="alert">{text()}</p>}</Show>
        <button type="button" onClick={() => void props.signOut()}>
          Sign out
        </button>
      </EntryPage>
    );
  const root = () => `/${props.aud}`;
  const base = () => `${root()}/`;
  const path = () => props.address.url().pathname.slice(base().length);
  const allowed = (operation: string, params: Record<string, string>) =>
    props.holds(operation, params.project, params.env) &&
    (!params.env || props.holds(envRoutes.status.route.operation, params.project, params.env));
  const selected = createMemo(() => {
    for (const section of props.routes)
      for (const route of [...section.screens, ...(section.routes ?? [])]) {
        const params = matchPath(route.path, path());
        if (!params || !allowed(route.operation, params)) continue;
        params.aud = props.aud;
        return { route, params };
      }
    return undefined;
  });
  // control.mine includes only active projects. Project reads update this list after a toggle.
  const [activeProjects, setActiveProjects] = createSignal(new Set(mine.projects.map((entry) => entry.project)));
  const [principal, setPrincipal] = createSignal<{ id: string; name: string }>();
  const [collapsed, setCollapsed] = createSignal(false);
  let main: HTMLElement | undefined;
  let heading: HTMLHeadingElement | undefined;
  function Destination(): JSX.Element {
    const current = untrack(selected);
    if (!current) return <p>No screens available</p>;
    const { route, params } = current;
    onCleanup(() => setPrincipal(undefined));
    return (
      <route.component
        reportProjectActive={(active) => {
          if (activeProjects().has(params.project!) === active) return;
          const names = new Set(activeProjects());
          if (active) names.add(params.project!);
          else names.delete(params.project!);
          setActiveProjects(names);
        }}
        reportPrincipal={(record) =>
          setPrincipal({ id: params.principal!, name: record.display_name.trim() || record.email })
        }
        transport={props.transport}
        holds={(operation, project, env) => props.holds(operation, project ?? params.project, env ?? params.env)}
        controlMine={mine}
        params={params}
        search={queryValues(props.address.url().searchParams)}
        open={(path) => props.address.navigate(`${base()}${path}`)}
      />
    );
  }
  const scroll = () => selected()?.route.scroll ?? "main";
  const breadcrumbs = () => {
    const entries = [{ label: props.title, href: root() }];
    const parts = path().split("/").filter(Boolean);
    const routes = props.sections.flatMap((section) => [...section.screens, ...(section.routes ?? [])]);
    const destination = routes.find((route) => matchPath(route.path, parts.join("/")));
    for (let index = 0; index < parts.length; index += 1) {
      const path = parts.slice(0, index + 1).join("/");
      const route = routes.find((route) => {
        const params = matchPath(route.path, path);
        return (
          params &&
          allowed(route.operation, params) &&
          (!destination || destination.path === route.path || destination.path.startsWith(`${route.path}/`))
        );
      });
      if (route) {
        const section = props.sections.find((section) => section.routes?.includes(route));
        const home = section?.screens[0];
        if (entries.length === 1 && home && home.path !== path && props.holds(home.operation)) {
          entries.push({ label: section!.label, href: `${base()}${home.path}` });
        }
        const screenSection = props.sections.find((section) => section.screens.some((screen) => screen === route));
        const label = screenSection?.screens.length === 1 ? screenSection.label : route.label;
        const segment = route.path.split("/").at(-1)!;
        const params = matchPath(route.path, path)!;
        if (params.env && !activeProjects().has(params.project!) && index < parts.length - 1) continue;
        entries.push({
          label:
            segment === ":principal"
              ? principal()?.id === params.principal
                ? principal()!.name
                : params.principal!.slice(0, 8)
              : (label ?? params[segment.slice(1)] ?? parts[index]!),
          href: `${base()}${path}`,
        });
      } else if (index === parts.length - 1) {
        entries.push({ label: "No page here", href: `${base()}${path}` });
      }
    }
    if (!parts.length && selected()) entries.push({ label: "Control", href: root() });
    return entries;
  };
  const trail = createMemo(breadcrumbs);
  const title = () => trail().at(-1)!.label;
  createEffect(title, (label) => {
    document.title = label + " | WAMN";
  });
  createEffect(path, () => {
    heading?.focus({ preventScroll: true });
    if (main) main.scrollTop = 0;
  });
  return (
    <Show when={selected() || path() === ""} fallback={<MissingPage />}>
      <Frame
        navigationLabel="Primary navigation"
        toggleLabel="Navigation"
        closeLabel="Close sidebar"
        mainLabel={title()}
        mainRef={(node) => {
          main = node;
        }}
        navigationCollapsed={collapsed()}
        onNavigationCollapsedChange={setCollapsed}
        navigationHeader={(controls) => (
          <AccountMenu user={props.user} compact={controls.compact()} signOut={props.signOut} />
        )}
        footer="WAMN"
        mainPadding={scroll() === "content" ? "none" : undefined}
        scroll={scroll()}
        header={
          <>
            <Breadcrumbs aria-label="Platform location" separator="/">
              <Breadcrumbs.List>
                <For each={trail()} keyed={false}>
                  {(entry, index) => (
                    <Breadcrumbs.Item>
                      <Show when={index > 0}>
                        <Breadcrumbs.Separator />
                      </Show>
                      <Show
                        when={index < trail().length - 1}
                        fallback={
                          <h1
                            class="ui-dashboard-title"
                            tabindex={-1}
                            ref={(node) => {
                              heading = node;
                            }}
                          >
                            <Breadcrumbs.Current>{entry().label}</Breadcrumbs.Current>
                          </h1>
                        }
                      >
                        <NavigationLink
                          as={Breadcrumbs.Link}
                          href={entry().href}
                          navigate={props.address.navigate}
                          data-ui-text="system"
                        >
                          {entry().label}
                        </NavigationLink>
                      </Show>
                    </Breadcrumbs.Item>
                  )}
                </For>
              </Breadcrumbs.List>
            </Breadcrumbs>
            <Show when={props.signOutError}>{(text) => <p role="alert">{text()}</p>}</Show>
          </>
        }
        navigation={(navigation) =>
          props.sections.length ? (
            <ControlNavigation
              org={props.title}
              aud={props.aud}
              mine={mine}
              projectActive={activeProjects().has(selected()?.params.project ?? "")}
              holds={props.holds}
              params={selected()?.params ?? {}}
              address={props.address}
              transport={props.transport}
              navigation={navigation}
            />
          ) : null
        }
      >
        <Show when={props.address.url().pathname} keyed>
          {(_path) => <Destination />}
        </Show>
      </Frame>
    </Show>
  );
}
