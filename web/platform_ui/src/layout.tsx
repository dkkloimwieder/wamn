import { createMemo, For, Show } from "solid-js";
import type { JSX } from "@solidjs/web";
import { Breadcrumbs, DropdownMenu, Theme } from "@wfe/components";
import { ControlNavigation } from "./control-navigation";
import type { Transport } from "@wamn/web-runtime";
import { defineShell, ShellView } from "@wfe/shell";
import { EntryPage, MissingPage, NavigationLink, Page } from "./page";
import { matchPath, queryValues, type Address } from "./address";
import type { ScreenProps, ShellSection } from "./shell";

/** Load the layout only after the session and its permissions are ready. */
export default function Layout(props: {
  title: string;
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
  const mine = props.controlMine;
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
  const selected = createMemo(() => {
    for (const section of props.routes)
      for (const route of [...section.screens, ...(section.routes ?? [])]) {
        const params = matchPath(route.path, path());
        if (!params || !props.holds(route.operation, params.project)) continue;
        params.aud = props.aud;
        return { route, params };
      }
    return undefined;
  });
  const description = createMemo(() =>
    defineShell({
      id: "platform",
      audiences: [{ id: props.aud, label: props.title }],
      routes: [
        {
          id: props.address.url().pathname,
          label: selected()?.route.label ?? (selected() ? props.title : "No screens available"),
          view: "page",
          audience: props.aud,
        },
      ],
    }),
  );
  function Destination(): JSX.Element {
    const current = selected();
    if (!current) return <Page title="No screens available" />;
    const { route, params } = current;
    return (
      <route.component
        transport={props.transport}
        holds={(operation, project) => props.holds(operation, project ?? params.project)}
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
    const selected = routes.find((route) => matchPath(route.path, parts.join("/")));
    for (let index = 0; index < parts.length; index += 1) {
      const path = parts.slice(0, index + 1).join("/");
      const route = routes.find((route) => {
        const params = matchPath(route.path, path);
        return (
          params &&
          props.holds(route.operation, params.project) &&
          (!selected || selected.path === route.path || selected.path.startsWith(`${route.path}/`))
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
        entries.push({
          label: label ?? params[segment.slice(1)] ?? parts[index]!,
          href: `${base()}${path}`,
        });
      } else if (index === parts.length - 1) {
        entries.push({ label: "No page here", href: `${base()}${path}` });
      }
    }
    return entries;
  };
  return (
    <Show when={selected() || path() === ""} fallback={<MissingPage />}>
      <Theme>
        <ShellView
          description={description()}
          bindings={{
            audience: () => props.aud,
            route: () => props.address.url().pathname,
            href: (route) => route,
            views: { page: Destination },
            onAudienceChange: () => props.address.navigate(root()),
            onNavigate: props.address.navigate,
          }}
          style={{ height: "100dvh" }}
          scroll={scroll()}
          header={
            <>
              <Breadcrumbs aria-label="Platform location">
                <Breadcrumbs.List>
                  <For each={breadcrumbs()}>
                    {(entry, index) => (
                      <Breadcrumbs.Item>
                        <Show when={index() > 0}>
                          <Breadcrumbs.Separator />
                        </Show>
                        <Show
                          when={index() < breadcrumbs().length - 1}
                          fallback={
                            <Breadcrumbs.Current data-ui-text="system">{entry.label.toUpperCase()}</Breadcrumbs.Current>
                          }
                        >
                          <NavigationLink
                            as={Breadcrumbs.Link}
                            href={entry.href}
                            navigate={props.address.navigate}
                            data-ui-text="system"
                          >
                            {entry.label.toUpperCase()}
                          </NavigationLink>
                        </Show>
                      </Breadcrumbs.Item>
                    )}
                  </For>
                </Breadcrumbs.List>
              </Breadcrumbs>
              <div class="ui-dashboard-header-actions">
                <Show when={props.signOutError}>{(text) => <p role="alert">{text()}</p>}</Show>
                <DropdownMenu>
                  <DropdownMenu.Trigger aria-label="User menu">
                    User
                    <DropdownMenu.Icon />
                  </DropdownMenu.Trigger>
                  <DropdownMenu.Portal>
                    <DropdownMenu.Content>
                      <DropdownMenu.Item onSelect={() => void props.signOut()} data-ui-text="system">
                        Sign out
                      </DropdownMenu.Item>
                    </DropdownMenu.Content>
                  </DropdownMenu.Portal>
                </DropdownMenu>
              </div>
            </>
          }
          navigation={
            props.sections.length
              ? (navigation) => (
                  <ControlNavigation
                    org={props.title}
                    aud={props.aud}
                    mine={mine}
                    holds={props.holds}
                    params={selected()?.params ?? {}}
                    address={props.address}
                    transport={props.transport}
                    navigation={navigation}
                  />
                )
              : false
          }
        />
      </Theme>
    </Show>
  );
}
